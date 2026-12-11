"""Tests release/install-retroarch.sh and release/install-retroarch.command."""

import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

RELEASE = Path(__file__).resolve().parent.parent / "release"
LINUX_SCRIPT = RELEASE / "install-retroarch.sh"
MACOS_SCRIPT = RELEASE / "install-retroarch.command"


class InstallRetroArch(unittest.TestCase):
    def stage_zip_dir(self, root: Path, ext: str, script: Path) -> Path:
        pkg = root / "pkg"
        pkg.mkdir()
        (pkg / f"nesemu_libretro.{ext}").write_bytes(b"core-bytes")
        (pkg / "nesemu_libretro.info").write_text('corename = "nesemu"\n')
        dest = pkg / script.name
        shutil.copy2(script, dest)
        return dest

    def test_linux_reads_retroarch_cfg_and_detects_flatpak(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            home = root / "home"
            home.mkdir()
            script = self.stage_zip_dir(root, "so", LINUX_SCRIPT)

            # Native RetroArch with custom paths in retroarch.cfg
            native = home / ".config" / "retroarch"
            native.mkdir(parents=True)
            (native / "retroarch.cfg").write_text(
                'libretro_directory = "~/my-cores"\n'
                'libretro_info_path = ":/custom-info"\n'
            )

            # Flatpak RetroArch without retroarch.cfg (uses defaults)
            flatpak = home / ".var" / "app" / "org.libretro.RetroArch" / "config" / "retroarch"
            flatpak.mkdir(parents=True)

            env = {"HOME": str(home), "PATH": "/usr/bin:/bin"}
            done = subprocess.run([str(script)], capture_output=True, text=True, env=env)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual((home / "my-cores" / "nesemu_libretro.so").read_bytes(), b"core-bytes")
            self.assertIn("corename", (native / "custom-info" / "nesemu_libretro.info").read_text())
            self.assertEqual((flatpak / "cores" / "nesemu_libretro.so").read_bytes(), b"core-bytes")
            self.assertIn("corename", (flatpak / "info" / "nesemu_libretro.info").read_text())

    def test_linux_explicit_dir_and_fallback_default(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            home = root / "home"
            home.mkdir()
            script = self.stage_zip_dir(root, "so", LINUX_SCRIPT)
            env = {"HOME": str(home), "PATH": "/usr/bin:/bin"}

            # Explicit target directory
            custom = root / "custom" / "cores"
            (root / "custom" / "info").mkdir(parents=True)
            done = subprocess.run([str(script), str(custom)], capture_output=True, text=True, env=env)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertTrue((custom / "nesemu_libretro.so").is_file())
            self.assertTrue((root / "custom" / "info" / "nesemu_libretro.info").is_file())

            # Fallback when no RetroArch folder exists
            done = subprocess.run([str(script)], capture_output=True, text=True, env=env)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertTrue((home / ".config" / "retroarch" / "cores" / "nesemu_libretro.so").is_file())
            self.assertTrue((home / ".config" / "retroarch" / "info" / "nesemu_libretro.info").is_file())

    def test_macos_detects_application_support_and_cfg(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            home = root / "home"
            home.mkdir()
            script = self.stage_zip_dir(root, "dylib", MACOS_SCRIPT)
            app_support = home / "Library" / "Application Support" / "RetroArch"
            (app_support / "config").mkdir(parents=True)
            (app_support / "config" / "retroarch.cfg").write_text(
                'libretro_directory = ":/cores"\n'
                'libretro_info_path = ":/info"\n'
            )
            env = {"HOME": str(home), "PATH": "/usr/bin:/bin"}
            done = subprocess.run([str(script)], capture_output=True, text=True, env=env)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual((app_support / "cores" / "nesemu_libretro.dylib").read_bytes(), b"core-bytes")
            self.assertIn("corename", (app_support / "info" / "nesemu_libretro.info").read_text())


if __name__ == "__main__":
    unittest.main()
