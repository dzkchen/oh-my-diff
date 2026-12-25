import fcntl
import os
import pty
import select
import signal
import struct
import subprocess
import termios


class Terminal:
    def __init__(self, columns, rows):
        self.master, self.slave = pty.openpty()
        self.process = None
        self.size(self.slave, columns, rows)

    @staticmethod
    def size(descriptor, columns, rows):
        fcntl.ioctl(descriptor, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))

    def spawn(self, argv, cwd, env):
        self.process = subprocess.Popen(argv, cwd=cwd, env=env, stdin=self.slave, stdout=self.slave, stderr=self.slave,
                                        start_new_session=True)
        os.close(self.slave)
        self.slave = None
        return self.process

    def read(self, seconds):
        """What arrived, None if nothing did in time, or b"" once the terminal has closed."""
        if not select.select([self.master], [], [], seconds)[0]:
            return None
        try:
            return os.read(self.master, 65_536)
        except OSError:
            return b""

    def write(self, data):
        os.write(self.master, data)

    def resize(self, columns, rows):
        self.size(self.master, columns, rows)
        os.killpg(self.process.pid, signal.SIGWINCH)

    def stop(self):
        os.killpg(self.process.pid, signal.SIGTERM)
        try:
            self.process.wait(timeout=8)
        except subprocess.TimeoutExpired:
            os.killpg(self.process.pid, signal.SIGKILL)

    def close(self):
        if self.slave is not None:
            os.close(self.slave)
        os.close(self.master)
