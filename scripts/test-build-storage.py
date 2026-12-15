#!/usr/bin/env python3
"""Focused regression tests for DroidBridge build storage; no actual build or device write.
Copy to scripts/test-build-storage.py, then run python3 -B scripts/test-build-storage.py.
Can also be run from a packet with DB_STORAGE_MODULE pointing at the exact module.
"""
import importlib.util
import os
from pathlib import Path
import plistlib
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

MODULE = Path(os.environ.get('DB_STORAGE_MODULE', str(Path(__file__).with_name('build_storage.py'))))
spec = importlib.util.spec_from_file_location('build_storage_under_test', MODULE)
storage = importlib.util.module_from_spec(spec)
spec.loader.exec_module(storage)

# Both descendants are bounded even if the test or supervisor fails. The heartbeat
# detects a surviving writer, not merely a PID that might be a zombie.
WRITER = r'''
import os,signal,sys,time
from pathlib import Path
base=Path(sys.argv[1]); signal.signal(signal.SIGTERM,signal.SIG_IGN)
(base/'writer.pid').write_text(str(os.getpid()))
for i in range(100):
    tmp=base/'heartbeat.tmp'; tmp.write_text(str(i)); tmp.replace(base/'heartbeat')
    time.sleep(.08)
'''
PARENT = r'''
import os,subprocess,sys,time
from pathlib import Path
base=Path(sys.argv[1]); (base/'group').write_text(str(os.getpgrp()))
subprocess.Popen([sys.executable,'-c',sys.argv[2],str(base)],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
for i in range(100):
    if (base/'heartbeat').exists() and (base/'writer.pid').exists(): break
    time.sleep(.02)
else: sys.exit(70)
if sys.argv[3]=='hold': time.sleep(20)
'''

@unittest.skipUnless(os.name == 'posix', 'requires POSIX process groups')
class StorageRegression(unittest.TestCase):
    def run_case(self, hold):
        with tempfile.TemporaryDirectory(prefix='db-storage-regression-') as t:
            root = Path(t)
            cmd = [sys.executable, '-c', PARENT, t, WRITER, 'hold' if hold else 'exit']
            old_handlers = {s: signal.getsignal(s) for s in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT)}
            try:
                if hold:
                    # No real filesystem exhaustion: force the exact reserve-check branch.
                    with patch.object(storage, 'disk_space', side_effect=ValueError('synthetic low capacity')):
                        with self.assertRaises(ValueError):
                            storage.monitored(cmd, {}, [(root, root.stat().st_dev, 12)])
                else:
                    try:
                        result = storage.monitored(cmd, {}, [])
                    except ValueError as exc:
                        self.assertIn('descendant', str(exc))
                    else:
                        self.assertEqual(result, 0)
                self.assertTrue((root/'heartbeat').is_file(), 'fixture never started')
                before = (root/'heartbeat').read_text()
                time.sleep(.4)
                after = (root/'heartbeat').read_text()
                self.assertEqual(before, after, 'owned descendant continued writing after monitor returned')
            finally:
                # Only the fixture's own writer, after checking group membership.
                try:
                    pid = int((root/'writer.pid').read_text())
                    group = int((root/'group').read_text())
                    if group != os.getpgrp() and os.getpgid(pid) == group:
                        os.kill(pid, signal.SIGKILL)
                except (FileNotFoundError, ProcessLookupError):
                    pass
                for s, handler in old_handlers.items(): signal.signal(s, handler)
    def test_descendant_after_success(self):
        self.run_case(False)
    def test_descendant_after_low_space(self):
        self.run_case(True)

class RelocationRegression(unittest.TestCase):
    def test_external_source_and_output_same_volume(self):
        # Unit-level filesystem identity model. Actual UUID, image and physical
        # backing must still be tested on the Mac before moving anything.
        with tempfile.TemporaryDirectory() as t:
            volume = Path(t)
            source = volume/'worktrees'/'DroidBridge'
            host = Path('/System/Volumes/Data')
            real_stat = Path.stat
            class Device:
                def __init__(self, number): self.st_dev = number
            def fake_stat(path, *args, **kwargs):
                if path == host: return Device(101)
                if path == volume or path == source: return Device(202)
                return real_stat(path, *args, **kwargs)
            with patch.object(storage.platform,'system',return_value='Darwin'), \
                 patch.object(Path,'stat',fake_stat), \
                 patch.object(Path,'is_mount',return_value=True), \
                 patch.object(storage.subprocess,'check_output',return_value=plistlib.dumps({'FilesystemType':'apfs','VolumeUUID':'TEST-UUID'})):
                storage.require_volume(volume,'TEST-UUID',source,None,None)

if __name__ == '__main__':
    unittest.main(verbosity=2)
