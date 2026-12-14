"""Exercise installed shells against the real wrappers and a disposable host."""
import fcntl
import os
from pathlib import Path
import pty
import re
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unittest

ROOT = Path(__file__).resolve().parent.parent
WRAPPERS = ROOT / 'src' / 'shell'


@unittest.skipUnless(os.name == 'posix', 'Unix shell wrappers')
class ShellIntegrationTests(unittest.TestCase):
    def run_wrapper(self, shell, name, status=0, fail_mktemp=False):
        if sys.platform == "darwin" and any(0xDC80 <= ord(c) <= 0xDCFF for c in name):
            self.skipTest("macOS filesystem rejects non-Unicode path components; covered on Linux")
        executable = shutil.which(shell)
        if executable is None:
            if os.environ.get('GRAVITYFILE_REQUIRE_SHELLS') == '1':
                self.fail(f'Required qualification shell {shell} is not installed')
            self.skipTest(f'{shell} is not installed')
        with tempfile.TemporaryDirectory(prefix='gravityfile-shell-test-') as temporary:
            root = Path(temporary).resolve()
            target = root / name
            target.mkdir()
            binaries = root / 'bin'
            binaries.mkdir()
            marker = root / 'invoked'
            host = binaries / 'grav'
            host.write_text("""#!/usr/bin/env python3
import os, sys
from pathlib import Path
Path(os.environ['SHELL_TEST_MARKER']).touch()
# The handoff file travels in the environment: a flag would turn a
# subcommand into the explorer's directory argument.
if any(arg.startswith('--cwd-file') for arg in sys.argv[1:]):
    sys.exit(99)
path = os.environ['GRAVITYFILE_CWD_FILE']
Path(path).write_bytes(os.fsencode(os.environ['SHELL_TEST_TARGET']))
sys.exit(int(os.environ['SHELL_TEST_STATUS']))
""")
            host.chmod(0o700)
            if fail_mktemp:
                mktemp = binaries / 'mktemp'
                mktemp.write_text('#!/bin/sh\nexit 9\n')
                mktemp.chmod(0o700)
            env = dict(os.environ, PATH=str(binaries) + os.pathsep + os.environ['PATH'],
                       SHELL_TEST_TARGET=str(target), SHELL_TEST_STATUS=str(status),
                       SHELL_TEST_MARKER=str(marker), SHELL_TEST_WRAPPER=str(WRAPPERS / ('grav.' + shell)))
            if shell == 'fish':
                command = 'source "$SHELL_TEST_WRAPPER"; grav; set result $status; printf "%s" "$PWD"; exit $result'
                arguments = [executable, '--no-config', '-c', command]
            else:
                command = 'source "$SHELL_TEST_WRAPPER"; grav; result=$?; printf "%s" "$PWD"; exit "$result"'
                arguments = [executable, '-f', '-c', command]
            result = subprocess.run(arguments, cwd=root, env=env, capture_output=True, timeout=10)
            expected_status = 9 if fail_mktemp else status
            self.assertEqual(result.returncode, expected_status, result.stderr)
            expected = root if expected_status else target
            self.assertEqual(result.stdout, os.fsencode(expected), result.stderr)
            self.assertEqual(marker.exists(), not fail_mktemp)


def real_binary():
    """The grav under test: GRAVITYFILE_BIN, else target/debug/grav."""
    binary = Path(os.environ.get('GRAVITYFILE_BIN', ROOT / 'target' / 'debug' / 'grav'))
    if not binary.is_file():
        if os.environ.get('GRAVITYFILE_REQUIRE_SHELLS') == '1':
            raise AssertionError(f'{binary} is not built')
        return None
    return binary.resolve()


def shell_command(shell, wrapper, body):
    """Arguments that run `body` in a clean `shell` after loading the wrapper."""
    executable = shutil.which(shell)
    if executable is None:
        if os.environ.get('GRAVITYFILE_REQUIRE_SHELLS') == '1':
            raise AssertionError(f'Required qualification shell {shell} is not installed')
        return None
    flags = {'bash': ['--norc'], 'zsh': ['-f'], 'fish': ['--no-config']}[shell]
    return [executable, *flags, '-c', f'source "{wrapper}"\n{body}']


@unittest.skipUnless(os.name == 'posix', 'Unix shell wrappers')
class RealBinaryTests(unittest.TestCase):
    """The wrappers against the real grav, which fake hosts cannot vouch for."""

    def setUp(self):
        self.binary = real_binary()
        if self.binary is None:
            self.skipTest('grav is not built')
        self.temporary = tempfile.TemporaryDirectory(prefix='gravityfile-real-shell-')
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        (self.root / 'tmp').mkdir()
        (self.root / 'tree' / 'sub').mkdir(parents=True)
        (self.root / 'tree' / 'file-visible.txt').write_text('root')
        (self.root / 'tree' / 'sub' / 'deep-visible.txt').write_text('deep')
        self.env = dict(os.environ, TERM='xterm-256color', TMPDIR=str(self.root / 'tmp'),
                        PATH=str(self.binary.parent) + os.pathsep + os.environ['PATH'])
        self.env.pop('GRAVITYFILE_CWD_FILE', None)

    def command(self, shell, body):
        command = shell_command(shell, WRAPPERS / f'grav.{shell}', body)
        if command is None:
            self.skipTest(f'{shell} is not installed')
        return command

    def check_subcommands(self, shell):
        status = '$status' if shell == 'fish' else '$?'
        tree = self.root / 'tree'
        result = subprocess.run(
            self.command(shell, f'grav scan --top 1 "{tree}"; echo "scan={status}"\n'
                                f'grav scan "{tree}" -f json; echo "json={status}"\n'
                                f'grav completions bash >/dev/null; echo "completions={status}"\n'
                                f'grav scan "{tree}/missing"; echo "missing={status}"'),
            cwd=self.root, env=self.env, capture_output=True, timeout=30, stdin=subprocess.DEVNULL)
        out = result.stdout.decode()
        for expected in ('file-visible.txt', 'scan=0', 'schema_version', 'json=0',
                         'completions=0', 'missing=1'):
            self.assertIn(expected, out, result.stderr.decode())
        self.assertNotIn('unexpected argument', result.stderr.decode())
        self.assertEqual(list((self.root / 'tmp').iterdir()), [])

    def check_explorer_handoff(self, shell):
        """No arguments: the explorer runs on a terminal and the shell follows it."""
        tree = self.root / 'tree'
        body = f'cd "{tree}"; grav; echo; echo "status={"$status" if shell == "fish" else "$?"}"; echo "pwd=$PWD"'
        master, slave = pty.openpty()
        data = bytearray()
        process = None
        try:
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 30, 120, 0, 0))

            def setup():
                os.setsid()
                fcntl.ioctl(0, termios.TIOCSCTTY, 0)

            process = subprocess.Popen(self.command(shell, body), cwd=self.root, env=self.env,
                                       stdin=slave, stdout=slave, stderr=slave, preexec_fn=setup)

            def read_until(predicate):
                deadline = time.monotonic() + 30
                while time.monotonic() < deadline:
                    if select.select([master], [], [], 0.1)[0]:
                        try:
                            block = os.read(master, 65536)
                        except OSError:
                            block = b''
                        data.extend(block)
                    if predicate():
                        return
                    if process.poll() is not None:
                        while select.select([master], [], [], 0)[0]:
                            try:
                                block = os.read(master, 65536)
                            except OSError:
                                break
                            if not block:
                                break
                            data.extend(block)
                        if predicate():
                            return
                        raise AssertionError(f'shell ended early: {bytes(data[-2000:])!r}')
                raise TimeoutError('timeout: ' + re.sub(r'\x1b\[[0-9;?]*[A-Za-z]', '', data.decode(errors='replace'))[-600:])

            def command(text):
                start = len(data)
                os.write(master, b':')
                read_until(lambda: b'type command (q, cd, help...)' in data[start:])
                for key in text + b'\r':
                    os.write(master, bytes([key]))
                    time.sleep(0.05)

            read_until(lambda: b'file-visible' in data)
            start = len(data)
            command(b'cd sub')
            read_until(lambda: b'deep' in data[start:])
            command(b'q')
            read_until(lambda: process.poll() is not None and b'pwd=' in data)
            text = data.decode(errors='replace')
            self.assertIn('status=0', text)
            self.assertIn(f'pwd={tree / "sub"}', text)
        finally:
            if process is not None and process.poll() is None:
                process.kill()
                process.wait()
            os.close(master)
            os.close(slave)
        self.assertEqual(list((self.root / 'tmp').iterdir()), [])


def install_real_cases():
    for shell in ('bash', 'zsh', 'fish'):
        def subcommands(self, shell=shell):
            self.check_subcommands(shell)

        def handoff(self, shell=shell):
            self.check_explorer_handoff(shell)
        setattr(RealBinaryTests, f'test_{shell}_subcommands', subcommands)
        setattr(RealBinaryTests, f'test_{shell}_explorer_handoff', handoff)


def install_cases():
    for shell in ('bash', 'zsh', 'fish'):
        for label, name, status, failed in (
            ('ordinary', 'space and dollar $', 0, False),
            ('newlines', 'line\nending\n\n', 0, False),
            ('native', os.fsdecode(b'native-\xff\n'), 0, False),
            ('failed_host', 'must-not-enter', 7, False),
            ('failed_mktemp', 'must-not-launch', 0, True),
        ):
            def case(self, shell=shell, name=name, status=status, failed=failed):
                self.run_wrapper(shell, name, status, failed)
            setattr(ShellIntegrationTests, f'test_{shell}_{label}', case)


install_cases()
install_real_cases()
if __name__ == '__main__':
    unittest.main()
