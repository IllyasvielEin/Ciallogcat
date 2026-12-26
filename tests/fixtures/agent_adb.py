#!/usr/bin/env python3
"""Use the sandbox beside this link for inputs, the action gate and PID.

A live stream waits for the test action, avoiding a race with the initial
mark. Discovery, process samples and diagnostics use the strict ADB fixture.
"""
from pathlib import Path
import os, runpy, sys, time

root = Path(__file__).parent
if sys.argv[1:4] == ['-s', 'TEST-USB', 'logcat']:
    if '-d' in sys.argv:
        sys.stdout.buffer.write((root / 'threadtime').read_bytes())
    else:
        (root / 'adb.pid').write_text(str(os.getpid()))
        deadline = time.monotonic() + 35
        while not (root / 'release').exists() and time.monotonic() < deadline:
            time.sleep(.01)
        print('10-23 12:00:00.001 4343 4344 I Shop: opening cart', flush=True)
        print('10-23 12:00:00.002 4343 4344 E OkHttp: checkout timeout', flush=True)
        if os.name == 'nt':
            # The CLI stops the .cmd launcher. Release its pipes when it exits.
            import _winapi
            parent = _winapi.OpenProcess(0x00100000, False, os.getppid())
            _winapi.WaitForSingleObject(parent, 35000)
        else:
            time.sleep(max(0, deadline - time.monotonic()))
else:
    runpy.run_path(str(root / 'fake_adb.py'), run_name='__main__')
