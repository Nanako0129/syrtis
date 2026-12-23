#!/usr/bin/env python3
"""Run ../../scripts/check_agent_engine_pin.py against the Windows workspace.

Kept so `python scripts/check_agent_engine_pin.py` in windows/ still works; the
rules, the self-test and its fixtures live in the shared script.
"""
import runpy
import sys
from pathlib import Path

windows = Path(__file__).resolve().parents[1]
sys.argv[1:1] = ["--root", str(windows)]
runpy.run_path(str(windows.parent / "scripts" / "check_agent_engine_pin.py"), run_name="__main__")
