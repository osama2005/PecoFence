"""Verify the real fork binary leaves a disposable stock profile and Run entries untouched."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import uuid
import winreg

RUN = r"Software\Microsoft\Windows\CurrentVersion\Run"
PRODUCTS = ("PecoFence", "openFence", "PecoFenceArabic")

def lookup(key, name):
    try:
        return winreg.QueryValueEx(key, name)
    except FileNotFoundError:
        return None

def restore(key, name, old):
    if old is None:
        try:
            winreg.DeleteValue(key, name)
        except FileNotFoundError:
            pass
    else:
        winreg.SetValueEx(key, name, 0, old[1], old[0])

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    binary = parser.parse_args().binary.resolve()
    loader = Path(__file__).resolve().parents[1] / "third_party/webview2/WebView2Loader.x64.dll"
    with tempfile.TemporaryDirectory(prefix="pecofence-profile-qa-") as directory:
        root = Path(directory)
        bin_dir, roaming, local = [root / x for x in ("binary", "roaming", "local")]
        for d in (bin_dir, roaming, local):
            d.mkdir()
        for name in ("pecofence.exe", "pecofence-watchdog.exe", "pecofence-shell.exe"):
            shutil.copy2(binary.parent / name, bin_dir / name)
        shutil.copy2(loader, bin_dir / "WebView2Loader.dll")
        env = dict(os.environ, APPDATA=str(roaming), LOCALAPPDATA=str(local),
                   PECOFENCE_INSTANCE="release-isolation-" + uuid.uuid4().hex[:10],
                   RUST_LOG="info")
        for key in ("PECOFENCE_UPDATE_URL", "OPENFENCE_UPDATE_URL",
                    "PECOFENCE_UPDATE_SITE_URL", "OPENFENCE_UPDATE_SITE_URL"):
            env.pop(key, None)

        def run(*args):
            result = subprocess.run([str(bin_dir / "pecofence.exe"), "--no-hide-icons",
                                     *args, "--exit-after", "2000"], cwd=bin_dir,
                                    env=env, timeout=24)
            assert result.returncode == 0, f"Native exit {result.returncode}"

        # Seed the fork itself to get a real, complete schema; never load a user profile.
        run("--portable")
        native_seed = bin_dir / "config" / "config.json"
        assert native_seed.is_file()
        exported = json.loads(native_seed.read_text(encoding="utf-8"))
        exported["settings"]["language"] = "en"
        exported["settings"]["autostart"] = True
        exported["layouts"][0]["fences"][0]["title"] = "STOCK-PROFILE-ISOLATION-CANARY"
        canary = json.dumps(exported, ensure_ascii=False).encode("utf-8")
        stock = {}
        for basename in ("PecoFence", "OpenFence"):
            path = roaming / basename / "config.json"
            path.parent.mkdir()
            path.write_bytes(canary)
            stock[path] = canary
        marker = local / "PecoFence" / "usage.off"
        marker.parent.mkdir()
        marker.write_bytes(b"Stock settings must be left alone")
        with winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER, RUN, 0, winreg.KEY_READ | winreg.KEY_WRITE) as key:
            before = {name: lookup(key, name) for name in PRODUCTS}
            try:
                for name in PRODUCTS[:2]:
                    winreg.SetValueEx(key, name, 0, winreg.REG_SZ, f'"{root / (name + ".exe")}"')
                restore(key, PRODUCTS[-1], None)
                untouched = {name: lookup(key, name) for name in PRODUCTS}
                run()
                own = roaming / "PecoFenceArabic" / "config.json"
                assert own.is_file(), "Installed mode did not write its own profile"
                payload = json.loads(own.read_text(encoding="utf-8"))
                assert not payload["settings"]["autostart"] and not payload["settings"]["autoCheckUpdates"]
                assert payload["layouts"][0]["fences"][0]["title"] != "STOCK-PROFILE-ISOLATION-CANARY"
                payload["settings"]["language"] = "ar"
                own.write_text(json.dumps(payload, ensure_ascii=False), encoding="utf-8")
                run()
                assert json.loads(own.read_text(encoding="utf-8"))["settings"]["language"] == "ar"
                assert all(path.read_bytes() == content for path, content in stock.items())
                assert marker.read_bytes() == b"Stock settings must be left alone"
                assert {name: lookup(key, name) for name in PRODUCTS} == untouched
            finally:
                for name, old in before.items():
                    restore(key, name, old)
        print("PASS: real fork binary preserved stock and legacy files and Run values; Arabic survived relaunch")

if __name__ == "__main__":
    main()
