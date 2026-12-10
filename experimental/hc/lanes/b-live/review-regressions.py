#!/usr/bin/env python3
"""Prove review regressions and lifecycle mutations in disposable source copies."""
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

REPO = Path(__file__).resolve().parents[4]
BASE = "94f50709bce7c435a1751abfb4581b6858a3a834"
APP = Path("integrations/herdr-app")
MAIN = APP / "mods/namedrop/main.js"
MODEL = APP / "mods/namedrop/model.js"
WORKFLOW = Path(".github/workflows/herdr-app.yml")


def run(root, pattern=None):
    command = ["node", "--test", "--test-reporter=tap"]
    if pattern:
        command.append("--test-name-pattern=" + re.escape(pattern))
    command.extend(str(path) for path in sorted((root / APP / "test").glob("*.test.js")))
    result = subprocess.run(command, cwd=root, text=True, capture_output=True, timeout=30)
    failures = re.findall(r"^not ok \d+ - (.+)$", result.stdout, re.MULTILINE)
    if result.returncode and not failures:
        raise AssertionError(result.stdout + result.stderr)
    return result, failures


def main():
    with tempfile.TemporaryDirectory(prefix="namedrop-review-") as directory:
        root = Path(directory)
        shutil.copytree(REPO / APP, root / APP, ignore=shutil.ignore_patterns("__pycache__"))
        (root / WORKFLOW).parent.mkdir(parents=True)
        originals = {path: (REPO / path).read_text() for path in (MAIN, MODEL, WORKFLOW)}
        for path, source in originals.items():
            (root / path).write_text(source)
        result, _ = run(root)
        assert result.returncode == 0, result.stdout + result.stderr
        print("Current code: all Node tests pass.")
        for path in originals:
            old = subprocess.run(["git", "show", f"{BASE}:{path}"], cwd=REPO, text=True, capture_output=True, check=True).stdout
            (root / path).write_text(old)
        result, failures = run(root)
        expected = [
            "status glyphs and words match Rust status_word followed by popup pills, with pinned theme tokens",
            "roster renders literal Rust statuses, sorts aliases, and focuses row terminals",
            "unknown status labels cannot index inherited object properties",
            "first observations seed history and newly blocked agents toast only once",
            "saved aliases seed notice history when the address list arrives",
            "notifications are limited to one per second and queued bursts above three collapse",
            "error toasts never open another mod copy",
            "action error titles trim stderr, cap at 160 characters, and name the failed action for blank stderr",
            "needs-you notification waits for a timer outside render",
            "render schedules work with its own context, never the init context",
            "pane focus alone never triggers a roster refresh",
            "needs-you toasts only observe the shown space and discard queued notices on a space change",
            "absent status has no Rust word and named shell panes display no agent",
            "unknown Rust status words capitalize and replace underscores and hyphens with spaces",
            "CI watches both Rust status sources on pull requests and pushes",
        ]
        assert sorted(failures) == sorted(expected), result.stdout + result.stderr
        print(f"Old code {BASE[:12]}: {len(failures)} expected failures.")
        for name in failures:
            print("  FAIL " + name)
        for path, source in originals.items():
            (root / path).write_text(source)
        source = originals[MAIN]
        mutations = [
            ("receiver closed guard", "const command = await nextCommand();\n        if (this.closed) return;", "const command = await nextCommand();", "closing while waiting for a command"),
            ("pre-exec closed guard", "const config = await this.config;\n        if (this.closed) return;", "const config = await this.config;", "closing before config resolves"),
            ("post-exec closed guard", 'const result = await exec(config.namedrop ?? "namedrop", ["hc", "action", name, "--terminal", terminal]);\n        if (this.closed) return;', 'const result = await exec(config.namedrop ?? "namedrop", ["hc", "action", name, "--terminal", terminal]);', "closing during an action exec"),
            ("close read timer cancel", "\n    this.readTimer?.cancel();", "", "close cancels the pending roster read timer itself"),
            ("scope read timer cancel", "\n      this.readTimer?.cancel();", "", "changing scopes cancels the old roster timer immediately"),
        ]
        for label, old, new, test in mutations:
            assert source.count(old) == 1, label
            (root / MAIN).write_text(source.replace(old, new))
            result, failures = run(root, test)
            assert result.returncode and len(failures) == 1 and test in failures[0], result.stdout + result.stderr
            print(f"Mutation {label}: rejected by {failures[0]}.")
            (root / MAIN).write_text(source)
        model = originals[MODEL]
        (root / MODEL).write_text(model.replace('.sort((a, b) => a.alias < b.alias ? -1 : a.alias > b.alias ? 1 : 0)', '.sort((a, b) => a.alias < b.alias ? 1 : a.alias > b.alias ? -1 : 0)'))
        result, failures = run(root, "roster renders literal Rust statuses")
        assert result.returncode and len(failures) == 1, result.stdout + result.stderr
        print("Mutation reverse roster order: rejected by literal roster test.")


if __name__ == "__main__":
    main()
