import ctypes
from ctypes import wintypes
import msvcrt
import os
import queue
import subprocess
import threading

kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
EXTENDED_STARTUPINFO_PRESENT, CREATE_UNICODE_ENVIRONMENT, PSEUDOCONSOLE = 0x80000, 0x400, 0x20016
STARTF_USESTDHANDLES = 0x100


class StartupInfo(ctypes.Structure):
    _fields_ = [("cb", wintypes.DWORD), ("reserved", wintypes.LPWSTR), ("desktop", wintypes.LPWSTR), ("title", wintypes.LPWSTR),
                *((name, wintypes.DWORD) for name in ("x", "y", "width", "height", "columns", "rows", "fill", "flags")),
                ("show", wintypes.WORD), ("reserved_bytes", wintypes.WORD), ("reserved2", ctypes.c_void_p),
                ("stdin", wintypes.HANDLE), ("stdout", wintypes.HANDLE), ("stderr", wintypes.HANDLE), ("attributes", ctypes.c_void_p)]


class ProcessInformation(ctypes.Structure):
    _fields_ = [("process", wintypes.HANDLE), ("thread", wintypes.HANDLE), ("pid", wintypes.DWORD), ("tid", wintypes.DWORD)]


class Coord(ctypes.Structure):
    _fields_ = [("columns", ctypes.c_short), ("rows", ctypes.c_short)]


kernel32.CreatePseudoConsole.argtypes = [Coord, wintypes.HANDLE, wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(ctypes.c_void_p)]
kernel32.CreatePseudoConsole.restype = kernel32.ResizePseudoConsole.restype = ctypes.c_long
kernel32.ResizePseudoConsole.argtypes = [ctypes.c_void_p, Coord]
kernel32.ClosePseudoConsole.argtypes = [ctypes.c_void_p]
kernel32.ClosePseudoConsole.restype = None
kernel32.InitializeProcThreadAttributeList.argtypes = [ctypes.c_void_p, wintypes.DWORD, wintypes.DWORD, ctypes.POINTER(ctypes.c_size_t)]
kernel32.UpdateProcThreadAttribute.argtypes = [ctypes.c_void_p, wintypes.DWORD, ctypes.c_size_t, ctypes.c_void_p, ctypes.c_size_t,
                                               ctypes.c_void_p, ctypes.c_void_p]
kernel32.CreateProcessW.argtypes = [wintypes.LPCWSTR, wintypes.LPWSTR, ctypes.c_void_p, ctypes.c_void_p, wintypes.BOOL, wintypes.DWORD,
                                    ctypes.c_void_p, wintypes.LPCWSTR, ctypes.c_void_p, ctypes.POINTER(ProcessInformation)]
kernel32.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
kernel32.GetExitCodeProcess.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
kernel32.TerminateProcess.argtypes = [wintypes.HANDLE, wintypes.UINT]
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]


def checked(ok):
    if not ok:
        raise ctypes.WinError(ctypes.get_last_error())


class Process:
    def __init__(self, handle, pid):
        self.handle, self.pid, self.returncode = handle, pid, None

    def poll(self):
        return self._ended(0)

    def wait(self, timeout=None):
        if self._ended(0xFFFFFFFF if timeout is None else int(timeout * 1000)) is None:
            raise subprocess.TimeoutExpired(str(self.pid), timeout)
        return self.returncode

    def _ended(self, milliseconds):
        if self.returncode is None and kernel32.WaitForSingleObject(self.handle, milliseconds) == 0:
            code = wintypes.DWORD()
            checked(kernel32.GetExitCodeProcess(self.handle, ctypes.byref(code)))
            self.returncode = code.value
        return self.returncode


class Terminal:
    def __init__(self, columns, rows):
        child_input, self.input = os.pipe()
        output, child_output = os.pipe()
        self.console, self.process, self.chunks = ctypes.c_void_p(), None, queue.Queue()
        try:
            status = kernel32.CreatePseudoConsole(Coord(columns, rows), msvcrt.get_osfhandle(child_input),
                                                  msvcrt.get_osfhandle(child_output), 0, ctypes.byref(self.console))
        finally:
            os.close(child_input)
            os.close(child_output)
        if status:
            os.close(self.input)
            os.close(output)
            raise OSError(f"CreatePseudoConsole failed: {status & 0xffffffff:#x}")
        self.reader = threading.Thread(target=self._read, args=(output,), daemon=True)
        self.reader.start()

    def _read(self, output):
        try:
            while chunk := os.read(output, 65_536):
                self.chunks.put(chunk)
        except OSError:
            pass
        finally:
            os.close(output)
            self.chunks.put(b"")

    def spawn(self, argv, cwd, env):
        size = ctypes.c_size_t()
        kernel32.InitializeProcThreadAttributeList(None, 1, 0, ctypes.byref(size))
        attributes = ctypes.create_string_buffer(size.value)
        checked(kernel32.InitializeProcThreadAttributeList(attributes, 1, 0, ctypes.byref(size)))
        checked(kernel32.UpdateProcThreadAttribute(attributes, 0, PSEUDOCONSOLE, self.console, ctypes.sizeof(self.console), None, None))
        startup = StartupInfo(cb=ctypes.sizeof(StartupInfo), flags=STARTF_USESTDHANDLES, attributes=ctypes.addressof(attributes))
        block = ctypes.create_unicode_buffer("".join(f"{key}={value}\0" for key, value in env.items()) + "\0")
        information = ProcessInformation()
        checked(kernel32.CreateProcessW(None, ctypes.create_unicode_buffer(subprocess.list2cmdline(map(str, argv))), None, None, False,
                                        EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT, block, str(cwd),
                                        ctypes.byref(startup), ctypes.byref(information)))
        kernel32.CloseHandle(information.thread)
        self.process = Process(information.process, information.pid)
        return self.process

    def read(self, seconds):
        """What arrived, None if nothing did in time, or b"" once the terminal has closed."""
        try:
            chunk = self.chunks.get(timeout=seconds)
        except queue.Empty:
            return None
        if not chunk:
            self.chunks.put(b"")
        return chunk

    def write(self, data):
        os.write(self.input, data)

    def resize(self, columns, rows):
        status = kernel32.ResizePseudoConsole(self.console, Coord(columns, rows))
        if status:
            raise OSError(f"ResizePseudoConsole failed: {status & 0xffffffff:#x}")

    def stop(self):
        kernel32.TerminateProcess(self.process.handle, 1)

    def close(self):
        kernel32.ClosePseudoConsole(self.console)
        self.reader.join(5)
        os.close(self.input)
        if self.process is not None:
            kernel32.CloseHandle(self.process.handle)
