import json
import os
import re
import select
import sys
import tempfile
import time
import unittest
from pathlib import Path

HELPER = os.environ.get("OMD_SANDBOX_BIN")


@unittest.skipUnless(sys.platform == "linux" and HELPER, "needs Linux and OMD_SANDBOX_BIN (the omd-sandbox helper)")
class SandboxedTerminalTests(unittest.TestCase):
    def test_job_control_works_inside_the_sandbox(self):
        import pty

        with tempfile.TemporaryDirectory() as scratch:
            policy = {"confine_files": True, "full_read": True, "write": [scratch], "network": "none"}
            pid, terminal = pty.fork()
            if pid == 0:
                os.environ.update({"HOME": scratch, "PS1": "$ ", "TERM": "dumb"})
                os.execv(HELPER, [HELPER, "--policy", json.dumps(policy), "--", "/bin/bash", "--norc", "--noprofile", "-i"])
            output = bytearray()

            def wait(phrase, seconds=10):
                deadline = time.monotonic() + seconds
                while phrase.encode() not in output:
                    self.assertLess(time.monotonic(), deadline, f"waiting for {phrase!r} in {output.decode(errors='replace')}")
                    if select.select([terminal], [], [], 0.1)[0]:
                        try:
                            output.extend(os.read(terminal, 4096))
                        except OSError:
                            break

            def send(text):
                os.write(terminal, text.encode())

            try:
                wait("$ ")
                send('echo "layers=$OMD_SANDBOX;"\n')
                wait("layers=landlock-")
                if os.environ.get("OMD_EXPECT_NAMESPACES") == "1":
                    wait(";\r\n")
                    layers = re.findall(r"layers=(landlock-[^;\r\n]*);", output.decode(errors="replace"))
                    self.assertTrue(layers, output.decode(errors="replace"))
                    for layer in ("mounts", "pids"):
                        self.assertIn(layer, re.split(r"[ ,]", layers[-1]), layers[-1])
                send("sleep 30\n")
                time.sleep(0.5)
                send("\x1a")
                wait("Stopped")
                send("bg; jobs\n")
                wait("Running")
                send("kill %1; wait; echo killed-$?\n")
                wait("Terminated")
                send("sleep 30 & kill -STOP %1; sleep 0.2; jobs\n")
                wait("Stopped")
                send("kill -CONT %1; kill %1; wait; echo cleaned\n")
                wait("cleaned")
                send("cat /proc/1/environ; echo status-$?\n")
                wait("status-1")
                send("exit\n")
                _, status = os.waitpid(pid, 0)
                self.assertEqual(os.waitstatus_to_exitcode(status), 0)
            finally:
                os.close(terminal)
                try:
                    os.kill(pid, 9)
                    os.waitpid(pid, 0)
                except (ProcessLookupError, ChildProcessError):
                    pass


if __name__ == "__main__":
    unittest.main()
