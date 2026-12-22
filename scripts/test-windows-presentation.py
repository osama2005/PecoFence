"""Native Presentation visibility; uses only a freshly seeded, disposable portable profile."""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import uuid

TITLES = ("PresentationNormal", "PresentationExcluded", "PresentationCollapsed")
LIVE = re.compile(
    r"\[(\w+)\] live hwnd=(\S+) visible=(true|false) rect=(\([^)]+\)) "
    r'title="(Presentation\w+)".*?\brolled=(true|false).*?\bshadow_visible=(true|false)'
)
TOGGLE = 'message {"type":"action","name":"togglePresentation"}'
SCRIPT = f"""sleep 1800
dump baseline
presentation-hotkey
sleep 500
dump hotkeyHidden
peek
quick-hide
sleep 350
dump heldHidden
{TOGGLE}
sleep 650
dump restoredBySettings
quick-hide
sleep 650
dump ordinaryQuickHide
{TOGGLE}
sleep 500
dump presentationAfterQuickHide
presentation-hotkey
sleep 650
dump restoredQuickHide
quick-show
sleep 650
dump finished
exit
"""

def states(text):
    snapshots = {}
    for phase, hwnd, visible, rect, title, rolled, shadow in LIVE.findall(text):
        snapshots.setdefault(phase, {})[title] = (hwnd, visible, rect, rolled, shadow)
    return snapshots

def verify(snapshots):
    expected = {
        "baseline": ("true", "true", "true"),
        "hotkeyHidden": ("false", "false", "false"),
        "heldHidden": ("false", "false", "false"),
        "restoredBySettings": ("true", "true", "true"),
        "ordinaryQuickHide": ("false", "true", "false"),
        "presentationAfterQuickHide": ("false", "false", "false"),
        "restoredQuickHide": ("false", "true", "false"),
        "finished": ("true", "true", "true"),
    }
    base = snapshots.get("baseline", {})
    assert all(t in base for t in TITLES), "Baseline fixture panels were not all created"
    for phase, expected_vis in expected.items():
        rows = snapshots.get(phase, {})
        for i, title in enumerate(TITLES):
            assert title in rows, f"{phase}: missing {title}"
            hwnd, visible, rect, rolled, shadow = rows[title]
            assert visible == expected_vis[i], f"{phase}: {title} visibility {visible}"
            assert (hwnd, rect) == (base[title][0], base[title][2]), f"{phase}: window recreated or geometry changed"
            assert rolled == ("true" if i == 2 else "false"), f"{phase}: changed collapsed state"
            assert shadow == (base[title][4] if visible == "true" else "false"), f"{phase}: shadow did not follow {title}"

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    source = parser.parse_args().binary.resolve().parent
    repo = Path(__file__).resolve().parents[1]
    with tempfile.TemporaryDirectory(prefix="pecofence-presentation-") as temp:
        root = Path(temp)
        for name in ("pecofence.exe", "pecofence-watchdog.exe", "pecofence-shell.exe"):
            shutil.copy2(source / name, root / name)
        shutil.copy2(repo / "third_party/webview2/WebView2Loader.x64.dll", root / "WebView2Loader.dll")
        exe = root / "pecofence.exe"
        instance = "presentation-fixture-" + uuid.uuid4().hex[:10]
        roaming, local = root / "roaming", root / "local"
        roaming.mkdir()
        local.mkdir()
        env = dict(os.environ, PECOFENCE_INSTANCE=instance, APPDATA=str(roaming),
                   LOCALAPPDATA=str(local), RUST_LOG="info")
        for name in ("PECOFENCE_UPDATE_URL", "OPENFENCE_UPDATE_URL",
                     "PECOFENCE_UPDATE_SITE_URL", "OPENFENCE_UPDATE_SITE_URL"):
            env.pop(name, None)
        def run(*args):
            result = subprocess.run(
                [str(exe), "--portable", "--no-hide-icons", *args], cwd=root,
                timeout=32, env=env, creationflags=subprocess.CREATE_NO_WINDOW,
            )
            assert result.returncode == 0, f"Native exit 0x{result.returncode & 0xffffffff:08X}"

        run("--exit-after", "2000")
        config_path = root / "config" / "config.json"
        config = json.loads(config_path.read_text(encoding="utf-8"))
        config["settings"]["language"] = "ar"
        config["settings"]["hideRealIcons"] = False
        config["settings"]["autostart"] = False
        config["settings"]["quickHide"]["enabled"] = True
        for layout in config["layouts"]:
            assert len(layout["fences"]) >= 3, "Expected at least three seeded native fences"
            for i, title in enumerate(TITLES):
                fence = layout["fences"][i]
                fence["title"] = title
                fence["excludeFromQuickHide"] = i == 1
                fence["rolledUp"] = i == 2
                fence["hideWhenEmpty"] = False
                fence["view"]["autoHeight"] = False
        config_path.write_text(json.dumps(config, ensure_ascii=False), encoding="utf-8")
        script = root / "presentation.txt"
        script.write_text(SCRIPT, encoding="utf-8")
        run("--test-script", str(script), "--exit-after", "14000")
        log_path = local / "PecoFenceArabic" / f"pecofence.{instance}.log"
        log = log_path.read_text(encoding="utf-8", errors="replace")
        verify(states(log))
        assert "render shutdown: compositor closed" in log
        print("PASS: Presentation hides ordinary, excluded and collapsed panels including shadows; native hotkey and Settings restore exact window identities, visibility and geometry; ordinary exclusions survive.")

if __name__ == "__main__":
    main()
