#!/usr/bin/env python3
"""Generate pure-offline OpenCC (Apache-2.0) Simplified/Traditional tables for `tact-core`.

Downloads (and caches in `target/dict-sources/`) OpenCC's STCharacters.txt, STPhrases.txt,
TSCharacters.txt, and TSPhrases.txt, then writes compact `.rodata`-friendly static sorted
slices into `core-rust/tact-core/src/ime/script_tables.rs`.
"""

from __future__ import annotations

import time
import urllib.request
from pathlib import Path

OPENCC_FILES = (
    "STCharacters.txt",
    "STPhrases.txt",
    "TSCharacters.txt",
    "TSPhrases.txt",
)
OPENCC_BASE_URL = "https://raw.githubusercontent.com/BYVoid/OpenCC/master/data/dictionary/"

# Traditional variants that happen to exist in GB2312 but must still be treated
# as Traditional-only in Simplified input mode.
GB2312_TRAD_ONLY_KEEP = {"後", "夥"}


def download_with_retry(url: str, dest: Path) -> Path:
    if dest.exists() and dest.stat().st_size > 256:
        return dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_suffix(dest.suffix + ".part")
    for attempt in range(1, 6):
        try:
            req = urllib.request.Request(
                url, headers={"User-Agent": "TactInput-ScriptTableGen/0.8.2"}
            )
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


def parse_single_char_map(path: Path) -> dict[str, str]:
    mapping: dict[str, str] = {}
    with path.open("r", encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line or line.startswith("#") or "\t" not in line:
                continue
            k, v_raw = line.split("\t", 1)
            k = k.strip()
            if len(k) != 1:
                continue
            targets = v_raw.strip().split()
            if not targets or len(targets[0]) != 1:
                continue
            mapping[k] = targets[0]
    return mapping


def parse_phrase_diffs(path: Path, char_map: dict[str, str]) -> list[tuple[str, str]]:
    diffs: dict[str, str] = {}
    with path.open("r", encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line or line.startswith("#") or "\t" not in line:
                continue
            k, v_raw = line.split("\t", 1)
            k = k.strip()
            targets = v_raw.strip().split()
            if len(k) < 2 or not targets:
                continue
            target = targets[0]
            naive = "".join(char_map.get(c, c) for c in k)
            if target != naive and k not in diffs:
                diffs[k] = target
    return sorted(diffs.items(), key=lambda kv: kv[0])


def is_gb2312(ch: str) -> bool:
    try:
        ch.encode("gb2312")
        return True
    except UnicodeEncodeError:
        return False


def rust_char_literal(ch: str) -> str:
    if ch == "\\":
        return "'\\\\'"
    if ch == "'":
        return "'\\''"
    return f"'{ch}'"


def rust_str_literal(s: str) -> str:
    escaped = s.replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'


def main() -> int:
    repo_root = Path(__file__).resolve().parent.parent
    cache_dir = repo_root / "target" / "dict-sources"
    out_path = repo_root / "core-rust" / "tact-core" / "src" / "ime" / "script_tables.rs"

    paths: dict[str, Path] = {}
    for fname in OPENCC_FILES:
        paths[fname] = download_with_retry(OPENCC_BASE_URL + fname, cache_dir / fname)

    st_all = parse_single_char_map(paths["STCharacters.txt"])
    ts_all = parse_single_char_map(paths["TSCharacters.txt"])

    st_chars = sorted((k, v) for k, v in st_all.items() if k != v)
    ts_chars = sorted((k, v) for k, v in ts_all.items() if k != v)

    trad_only = sorted(
        t
        for t, s in ts_all.items()
        if t != s
        and t not in st_all
        and ((not is_gb2312(t)) or (t in GB2312_TRAD_ONLY_KEEP))
    )

    st_phrases = parse_phrase_diffs(paths["STPhrases.txt"], st_all)
    ts_phrases = parse_phrase_diffs(paths["TSPhrases.txt"], ts_all)

    st_max_chars = max((len(k) for k, _ in st_phrases), default=2)
    ts_max_chars = max((len(k) for k, _ in ts_phrases), default=2)

    lines: list[str] = [
        "//! Auto-generated from OpenCC (Apache-2.0) by scripts/gen_script_tables.py.",
        "//!",
        "//! Sorted static `.rodata` slices enabling binary-search Simplified <-> Traditional conversion",
        "//! with zero heap allocation and zero network dependencies.",
        "",
        f"pub const ST_PHRASE_MAX_CHARS: usize = {st_max_chars};",
        f"pub const TS_PHRASE_MAX_CHARS: usize = {ts_max_chars};",
        "",
        "pub const TRAD_ONLY_CHARS: &[char] = &[",
    ]
    for ch in trad_only:
        lines.append(f"    {rust_char_literal(ch)},")
    lines.append("];")
    lines.append("")

    lines.append("pub const ST_CHARS: &[(char, char)] = &[")
    for k, v in st_chars:
        lines.append(f"    ({rust_char_literal(k)}, {rust_char_literal(v)}),")
    lines.append("];")
    lines.append("")

    lines.append("pub const TS_CHARS: &[(char, char)] = &[")
    for k, v in ts_chars:
        lines.append(f"    ({rust_char_literal(k)}, {rust_char_literal(v)}),")
    lines.append("];")
    lines.append("")

    lines.append("pub const ST_PHRASES: &[(&str, &str)] = &[")
    for k, v in st_phrases:
        lines.append(f"    ({rust_str_literal(k)}, {rust_str_literal(v)}),")
    lines.append("];")
    lines.append("")

    lines.append("pub const TS_PHRASES: &[(&str, &str)] = &[")
    for k, v in ts_phrases:
        lines.append(f"    ({rust_str_literal(k)}, {rust_str_literal(v)}),")
    lines.append("];")
    lines.append("")

    out_path.write_text("\n".join(lines), encoding="utf-8")
    print(
        f"Generated {out_path}: TRAD_ONLY_CHARS={len(trad_only)}, "
        f"ST_CHARS={len(st_chars)}, TS_CHARS={len(ts_chars)}, "
        f"ST_PHRASES={len(st_phrases)} (max={st_max_chars}), "
        f"TS_PHRASES={len(ts_phrases)} (max={ts_max_chars})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
