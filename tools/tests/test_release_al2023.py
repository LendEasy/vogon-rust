"""Offline release-script integration tests: real Git/tar/checksums, fake Docker export."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tarfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "release-al2023.sh"
DOCKER = '''#!/usr/bin/env python3
import hashlib, os, pathlib, sys, tarfile
args=sys.argv[1:]
if args in (["info"], ["buildx","version"]): sys.exit(0)
assert args[:2] == ["buildx", "build"]
source=pathlib.Path(args[-1])
assert (source/"Dockerfile.al2023").read_text()=="committed source\\n"
assert not (source/"untracked-secret").exists()
out=pathlib.Path(args[args.index("--output")+1].split("dest=",1)[1]); out.mkdir(parents=True)
revision=args[args.index("--build-arg")+1].split("=",1)[1]
if os.getenv("FAIL_MODE")=="revision": revision="wrong"
(out/"BUILD-INFO").write_text("source_revision="+revision+"\\n")
for name in ["vogon-gateway","vogon-echo-turn-service"]: (out/name).write_bytes(b"binary fixture")
(out/"SHA256SUMS").write_text("".join(hashlib.sha256((out/n).read_bytes()).hexdigest()+"  "+n+"\\n" for n in ["vogon-gateway","vogon-echo-turn-service"]))
with tarfile.open(out/"vogon-rust-al2023-x86_64.tar.gz","w:gz") as tar:
 for n in ["vogon-gateway","vogon-echo-turn-service","BUILD-INFO","SHA256SUMS"]: tar.add(out/n,arcname=n)
if os.getenv("FAIL_MODE")=="checksum": (out/"vogon-gateway").write_bytes(b"corrupt")
if os.getenv("FAIL_MODE")=="archive":
 (out/"vogon-gateway").write_bytes(b"different binary")
 (out/"SHA256SUMS").write_text("".join(hashlib.sha256((out/n).read_bytes()).hexdigest()+"  "+n+"\\n" for n in ["vogon-gateway","vogon-echo-turn-service"]))
'''


class ReleaseTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.repo = self.root / "repo"
        (self.repo / "tools").mkdir(parents=True)
        shutil.copy2(SCRIPT, self.repo / "tools/release-al2023.sh")
        (self.repo / "deploy/al2023").mkdir(parents=True)
        shutil.copy2(SCRIPT.parent.parent / "deploy/al2023/install-release.sh",
                     self.repo / "deploy/al2023/install-release.sh")
        (self.repo / "Dockerfile.al2023").write_text("committed source\n")
        self.git("init", "-q")
        self.git("add", ".")
        self.git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "fixture")
        (self.repo / "Dockerfile.al2023").write_text("uncommitted change\n")
        (self.repo / "untracked-secret").write_text("must not enter build")
        (self.root / "bin").mkdir()
        docker = self.root / "bin/docker"
        docker.write_text(DOCKER)
        docker.chmod(0o755)
        self.env = dict(os.environ, PATH=str(self.root / "bin") + os.pathsep + os.environ["PATH"])
        self.output = self.root / "releases"

    def git(self, *args):
        return subprocess.run(["git", "-C", str(self.repo), *args], check=True, capture_output=True)

    def run_release(self, mode="", name="release-one"):
        return subprocess.run(["bash", str(self.repo / "tools/release-al2023.sh"), "--name", name,
                               "--output", str(self.output)], env=dict(self.env, FAIL_MODE=mode), capture_output=True, text=True)

    def test_committed_snapshot_and_transfer_checksum(self):
        result = self.run_release()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        release = self.output / "release-one"
        self.assertTrue((release / "READY").exists())
        unpacked = self.root / "unpacked"
        unpacked.mkdir()
        with tarfile.open(release / "release-one.tar.gz") as archive:
            archive.extractall(unpacked, filter="data")
        self.assertTrue((unpacked / "install-release.sh").is_file())
        self.assertIn("release=release-one", (unpacked / "RELEASE-INFO").read_text())
        subprocess.run(["sha256sum", "-c", "SHA256SUMS"], cwd=unpacked, check=True, capture_output=True)
        subprocess.run(["sha256sum", "-c", "release-one.tar.gz.sha256"], cwd=release, check=True, capture_output=True)
        self.assertFalse(list(release.glob(".work-*")))
        self.assertNotEqual(self.run_release().returncode, 0)  # no overwrite

    def test_corrupt_export_rejected(self):
        self.assertNotEqual(self.run_release("checksum").returncode, 0)
        self.assertFalse((self.output / "release-one/READY").exists())

    def test_mismatched_archive_rejected(self):
        self.assertNotEqual(self.run_release("archive").returncode, 0)
        self.assertFalse((self.output / "release-one/READY").exists())

    def test_wrong_build_revision_rejected(self):
        self.assertNotEqual(self.run_release("revision").returncode, 0)
        self.assertFalse((self.output / "release-one/READY").exists())

    def test_path_traversal_name_rejected(self):
        self.assertNotEqual(self.run_release(name="../outside").returncode, 0)
        self.assertFalse((self.root / "outside").exists())


if __name__ == "__main__":
    unittest.main()
