"""Exercise EC2 staging and rollback with fake sudo/systemd; never touch host services."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

INSTALLER = Path(__file__).resolve().parents[2] / "deploy/al2023/install-release.sh"


class InstallerTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        base = Path(self.temp.name)
        self.bundle = base / "bundle"
        self.root = base / "installation"
        self.bin = base / "bin"
        for path in (self.bundle, self.bin, self.root / "venv/bin", self.root / "releases/previous"):
            path.mkdir(parents=True)
        shutil.copy2(INSTALLER, self.bundle / "install-release.sh")
        for name in ("vogon-gateway", "vogon-echo-turn-service"):
            (self.bundle / name).write_text('#!/bin/sh\nexit "${CHECK_FAILURE:-0}"\n')
        (self.bundle / "BUILD-INFO").write_text("source_revision=fixture\n")
        (self.bundle / "RELEASE-INFO").write_text("release=test-release\n")
        (self.bundle / "SHA256SUMS").write_text(''.join(
            hashlib.sha256(p.read_bytes()).hexdigest() + "  ./" + p.name + "\n"
            for p in sorted(self.bundle.iterdir())))
        previous = self.root / "releases/previous/vogon-gateway"
        previous.write_text("#!/bin/sh\nexit 0\n")
        previous.chmod(0o755)
        (self.root / "current").symlink_to(previous.parent)
        (self.root / "venv/bin/python").symlink_to(sys.executable)
        self.config = base / "gateway.env"
        self.config.write_text("# retained configuration\n")
        self.log = base / "commands.log"
        self.env = dict(os.environ, PATH=str(self.bin) + os.pathsep + os.environ['PATH'],
                        TEST_ROOT=str(self.root), TEST_LOG=str(self.log))
        self.command("id", '#!/bin/sh\nif [ "$1" = -u ]; then echo 0; else echo codelexin; fi\n')
        self.command("sudo", '''#!/bin/sh
printf 'sudo %s %s\\n' "$1" "$2" >> "$TEST_LOG"
[ "$1" = -u ] && [ "$2" = codelexin ] || exit 9
shift 2
exec "$@"
''')
        # Keep real file installation behavior, without privileged ownership changes.
        self.command("install", f'''#!{sys.executable}
import os,sys
args=[]; it=iter(sys.argv[1:])
for arg in it:
 if arg in ('-o','-g'): next(it)
 else: args.append(arg)
os.execv({shutil.which('install')!r},['install']+args)
''')
        self.command("systemctl", '''#!/bin/sh
printf 'systemctl %s\\n' "$*" >> "$TEST_LOG"
case "$1" in
 show) case "$4" in User) echo codelexin;; ExecStart) echo "$TEST_ROOT/current/vogon-gateway";; esac;;
 is-active) exit 0;;
 start) if [ "${START_FAILURE:-0}" = 1 ] && [ "$(readlink "$TEST_ROOT/current")" = "$TEST_ROOT/releases/test-release" ]; then exit 1; fi;;
esac
''')
        self.command("curl", '#!/bin/sh\nprintf \'{"ready":%s}\\n\' "${READY_RESULT:-true}"\n')
        self.command("sleep", '#!/bin/sh\nexit 0\n')

    def command(self, name, body):
        path = self.bin / name
        path.write_text(body)
        path.chmod(0o755)

    def run_install(self, activate=False, **env):
        args = ["bash", str(self.bundle / "install-release.sh"), "--root", str(self.root), "--env", str(self.config)]
        if activate:
            args.append("--activate")
        return subprocess.run(args, env=dict(self.env, **env), capture_output=True, text=True)

    def test_stage_checks_as_codelexin_and_preserves_current(self):
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual((self.root / "current").resolve().name, "previous")
        self.assertIn("sudo -u codelexin", self.log.read_text())
        self.assertNotIn("systemctl", self.log.read_text())
        self.assertEqual(self.run_install().returncode, 0)  # safe stage -> activate workflow

    def test_activation_and_ready(self):
        result = self.run_install(activate=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual((self.root / "current").resolve().name, "test-release")
        self.assertTrue((self.root / "previous-release.txt").read_text().strip().endswith("previous"))

    def test_reactivation_preserves_rollback_history(self):
        self.assertEqual(self.run_install(activate=True).returncode, 0)
        previous = (self.root / "previous-release.txt").read_text()
        self.assertEqual(self.run_install(activate=True).returncode, 0)
        self.assertEqual((self.root / "previous-release.txt").read_text(), previous)

    def test_start_failure_rolls_back(self):
        result = self.run_install(activate=True, START_FAILURE="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("restoring", result.stderr)
        self.assertEqual((self.root / "current").resolve().name, "previous")

    def test_readiness_failure_rolls_back(self):
        result = self.run_install(activate=True, READY_RESULT="false")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("restoring", result.stderr)
        self.assertEqual((self.root / "current").resolve().name, "previous")

    def test_failed_candidate_check_does_not_touch_service(self):
        result = self.run_install(activate=True, CHECK_FAILURE="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("systemctl", self.log.read_text())
        self.assertEqual((self.root / "current").resolve().name, "previous")

    def test_corrupt_package_rejected_before_install(self):
        (self.bundle / "vogon-gateway").write_text("corrupt")
        self.assertNotEqual(self.run_install().returncode, 0)
        self.assertFalse((self.root / "releases/test-release").exists())


if __name__ == '__main__':
    unittest.main()
