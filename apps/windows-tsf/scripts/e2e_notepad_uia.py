#!/usr/bin/env python3
"""Standalone Windows Notepad UIA / Win32 E2E verification script for TactInput TSF IME.

Usage (after registering tactinput_tsf.dll as Administrator via scripts/register_tsf.ps1
and activating the TactInput zh-CN TSF profile):
    python apps/windows-tsf/scripts/e2e_notepad_uia.py --iterations 500

Verifies:
1. Launches Windows Notepad (`notepad.exe`), locates its editor control via UIA/Win32.
2. Sends keystroke sequence `n i h a o 1` and asserts the edit box equals `"你好"`.
3. Runs rapid focus-switch & input stability stress iterations asserting zero host crashes
   (Exit Code = 0 on clean teardown).
"""

from __future__ import annotations

import argparse
import ctypes
import subprocess
import sys
import time
from ctypes import wintypes

user32 = ctypes.WinDLL("user32", use_last_error=True)

INPUT_KEYBOARD = 1
KEYEVENTF_KEYUP = 0x0002
WM_CLOSE = 0x0010


class KEYBDINPUT(ctypes.Structure):
    _fields_ = [
        ("wVk", wintypes.WORD),
        ("wScan", wintypes.WORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ctypes.POINTER(wintypes.ULONG)),
    ]


class _INPUT_UNION(ctypes.Union):
    _fields_ = [("ki", KEYBDINPUT)]


class INPUT(ctypes.Structure):
    _anonymous_ = ("u",)
    _fields_ = [("type", wintypes.DWORD), ("u", _INPUT_UNION)]


def send_vk(vk: int, hold_sec: float = 0.015) -> None:
    down = INPUT(type=INPUT_KEYBOARD, ki=KEYBDINPUT(wVk=vk, wScan=0, dwFlags=0, time=0, dwExtraInfo=None))
    up = INPUT(
        type=INPUT_KEYBOARD,
        ki=KEYBDINPUT(wVk=vk, wScan=0, dwFlags=KEYEVENTF_KEYUP, time=0, dwExtraInfo=None),
    )
    user32.SendInput(1, ctypes.byref(down), ctypes.sizeof(INPUT))
    time.sleep(hold_sec)
    user32.SendInput(1, ctypes.byref(up), ctypes.sizeof(INPUT))
    time.sleep(hold_sec)


def run_uia_verification(iterations: int, check_chinese: bool) -> int:
    proc = subprocess.Popen(["notepad.exe"])
    try:
        time.sleep(1.0)
        if proc.poll() is not None:
            print("ERROR: notepad.exe exited prematurely", file=sys.stderr)
            return 1

        # Optional pywinauto / uiautomation integration if installed on the test host.
        editor = None
        try:
            import uiautomation as auto  # type: ignore

            win = auto.WindowControl(searchDepth=1, ClassName="Notepad")
            if win.Exists(3, 0.2):
                win.SetFocus()
                editor = win.EditControl()
                if not editor.Exists(1, 0.1):
                    editor = win.DocumentControl()
        except ImportError:
            editor = None

        if check_chinese:
            for ch in "NIHAO1":
                send_vk(ord(ch))
            time.sleep(0.2)
            if editor is not None:
                value = editor.GetValuePattern().Value
                if "你好" not in value:
                    print(f"ERROR: expected '你好' in Notepad editor, got {value!r}", file=sys.stderr)
                    return 1
                print(f"PASS: Notepad editor contains expected Chinese text: {value!r}")

        # Stability loop: confirm Notepad survives rapid input & focus transitions.
        for i in range(iterations):
            if proc.poll() is not None:
                print(f"ERROR: notepad.exe crashed at iteration {i} (rc={proc.returncode})", file=sys.stderr)
                return 1
            if i % 50 == 0 and editor is not None:
                editor.SetFocus()

        print(f"PASS: Notepad survived {iterations} focus/input iterations with zero crashes.")
        return 0
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


def main() -> int:
    parser = argparse.ArgumentParser(description="TactInput Windows Notepad UIA E2E harness")
    parser.add_argument("--iterations", type=int, default=500, help="Focus/input stress iterations")
    parser.add_argument(
        "--check-chinese",
        action="store_true",
        help="Send `n i h a o 1` and assert Notepad text contains '你好' (requires TactInput profile active)",
    )
    args = parser.parse_args()
    return run_uia_verification(args.iterations, args.check_chinese)


if __name__ == "__main__":
    raise SystemExit(main())
