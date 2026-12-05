"""Mutation checks for the literals that Words must send to classification."""
import tempfile
import json
from pathlib import Path

import importlib.util
_spec = importlib.util.spec_from_file_location("words_literals", Path(__file__).with_name("words_literals.py"))
_module = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_module)
scan = _module.scan


def check(root, name, path, source, expected):
    target = root / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(source)
    try:
        literals = scan(root)
        rejected = [item for item in literals if item["role"] == "plain"]
        assert any(expected in item["text"] for item in rejected), (name, literals)
        print(f"rejected unclassified mutation: {name}")
    finally:
        target.unlink()


def main():
    with tempfile.TemporaryDirectory(prefix="nd-words-") as directory:
        root = Path(directory)
        (root / "src").mkdir()
        (root / "scripts").mkdir()
        cases = [
            ("tuple", "src/new.rs", 'fn f() { let _ = ("Close the Herdr popup", "pane"); }', "Herdr"),
            ("incomplete host table", "src/new.rs", 'fn f() { kind.text("Herdr popup", "pane"); }', "Herdr"),
            ("extra host arm", "src/new.rs", 'fn f() { kind.text("Herdr popup", "pane", "Herdr app", "extra"); }', "Herdr"),
            ("three-tuple", "src/new.rs", 'fn f() { let _ = ("Close the Herdr popup", "pane", 0); }', "Herdr"),
            ("Some tuple", "src/new.rs", 'fn f() { let _ = Some(("Close the Herdr popup", "pane")); }', "Herdr"),
            ("negated test-support", "src/new.rs", '#[cfg(not(feature = "test-support"))] fn f() { println!("Herdr popup"); }', "Herdr"),
            ("production tests filename", "src/new_tests.rs", 'fn f() { println!("Herdr popup"); }', "Herdr"),
            ("production tests.rs filename", "src/tests.rs", 'fn f() { println!("Herdr popup"); }', "Herdr"),
            ("shell unquoted", "scripts/new.sh", "echo Close the Herdr popup\n", "Herdr"),
            ("shell Rex space", "scripts/new.sh", "echo Rex space\n", "Rex space"),
            ("shell PY text heredoc", "scripts/new.sh", "cat <<PY\nHerdr popup\nPY\n", "Herdr"),
            ("shell unquoted heredoc", "scripts/new.sh", "cat <<EOF\nClose the Herdr popup\nEOF\n", "Herdr"),
            ("shell quoted heredoc", "scripts/new.sh", "cat <<'EOF'\nClose the Herdr popup\nEOF\n", "Herdr"),
            ("shell tab-stripped heredoc", "scripts/new.sh", "cat <<-EOF\n\tClose the Herdr popup\n\tEOF\n", "Herdr"),
            ("Python parenthesized string", "scripts/new.py", 'message = (\n"""Close the Herdr popup"""\n)\n', "Herdr"),
            ("Python same-line docstring", "scripts/new.py", '\"\"\"Docs\"\"\"; print("Herdr popup")\n', "Herdr"),
            ("Python non-docstring expression", "scripts/new.py", 'x = 1\n"""Close the Herdr popup"""\n', "Herdr"),
            ("Prefix", "src/new.rs", 'fn f() { println!("Press Prefix"); }', "Prefix"),
            ("Rex space", "src/new.rs", 'fn f() { println!("Rex space"); }', "Rex space"),
            ("Rex workspace", "src/new.rs", 'fn f() { println!("Rex workspace"); }', "Rex workspace"),
            ("Lua quoted", "src/rex_ui/module.lua", 'error("Herdr popup")', "Herdr"),
            ("Lua long string", "src/rex_ui/module.lua", 'error([=[Herdr popup]=])', "Herdr"),
            # A brace inside a string is no brace of the test module's body,
            # so the literal after the module is still read.
            ("brace in a test string", "src/new.rs", '#[cfg(test)]\nmod tests { fn t() { let _ = "{"; } }\nfn f() { println!("Herdr popup"); }', "Herdr"),
        ]
        for case in cases:
            check(root, *case)
        tables = [
            'fn f() { kind.text("Herdr popup", "bad Herdr Rex text", "Herdr app popup"); }',
            'const H: &str = "Herdr popup";\nconst R: &str = "bad Herdr Rex text";\nconst C: &str = "Herdr app popup";\nfn f() { kind.text(H, R, C); }',
            'const C: &str = "Herdr app popup";\nfn f() { kind.text("Herdr popup", "bad Herdr Rex text", C,); }',
        ]
        tables.append('fn f() { kind.text(H, R, C); }\nconst H: &str = "Herdr popup";\nconst R: &str = "bad Herdr Rex text";\nconst C: &str = "Herdr app popup";')
        for source in tables:
            target = root / "src/table.rs"
            target.write_text(source)
            arms = scan(root)
            assert sorted(
                (item["role"], item["text"]) for item in arms
            ) == [("hc-arm", "Herdr app popup"), ("herdr-arm", "Herdr popup"), ("rex-arm", "bad Herdr Rex text")], arms
            target.unlink()
        print("three-arm literal, constant, mixed and forward-constant tables preserve strict Rex classification")
        target = root / "src/table.rs"
        target.write_text('const H: &str = "Herdr popup";\nconst R: &str = "pane";\nconst C: &str = A;\nconst A: &str = R;\nfn f() { kind.text(H, R, C); }')
        arms = scan(root)
        assert {item["role"] for item in arms} == {"herdr-arm", "rex-arm", "hc-arm"}, arms
        target.write_text('fn f() { match kind { MuxKind::Rex => text.replace("Herdr pane", "bad Herdr Rex text"), MuxKind::Hc => text.replace("Herdr pane", "Herdr app pane").replace("Herdr workspace", "Herdr app space"), } }')
        arms = scan(root)
        assert any(item["role"] == "rex-arm" and item["text"] == "bad Herdr Rex text" for item in arms), arms
        assert {item["text"] for item in arms if item["role"] == "hc-arm"} == {"Herdr app pane", "Herdr app space"}, arms
        target.write_text('fn f() { match kind { MuxKind::Hc => text.replace("{", "}").replace("Herdr pane", "Herdr app pane"), Other::Hc => text.replace("Herdr pane", "bad Herdr Rex text"), } }')
        arms = scan(root)
        assert any(item["role"] == "hc-arm" and item["text"] == "Herdr app pane" for item in arms), arms
        assert any(item["role"] == "rex-arm" and item["text"] == "bad Herdr Rex text" for item in arms), arms
        target.unlink()
        print("aliased constants preserve both host roles; Hc replacements keep strict Rex replacements")
        target = root / "src/table.rs"
        target.write_text('fn f() { kind.text(\n"Herdr popup",\n"pane",\n"pane"); }')
        allowlist = root / "allowlist.json"
        allowlist.write_text(json.dumps(dict(printed=[], unprinted=[], unstaged=[dict(file="src/table.rs", line=1, text="pane", reason="Rex-only unstaged text")])))
        _module.relocate(allowlist, scan(root))
        assert json.loads(allowlist.read_text())["unstaged"][0]["line"] == 3
        target.unlink()
        print("unstaged Rex pin relocates independently of identical Hc text")
        target.write_text("\n\n/// Install Namedrop's Rex module and shared agent packages.\nfn f() {}")
        technical = dict(file="src/table.rs", line=1, text="Install Namedrop's Rex module and shared agent packages", reason="The shared binary offers its explicitly Rex-specific installer on all hosts.")
        entries = dict(printed=[], unprinted=[], unstaged=[], hc_technical=[technical])
        assert json.loads(_module.dumped(entries)) == entries
        allowlist.write_text(_module.dumped(entries))
        _module.relocate(allowlist, scan(root), root)
        technical["line"] = 3
        assert json.loads(allowlist.read_text()) == entries
        target.unlink()
        print("Hc technical allowance survives dump and relocates its documentation source pin")
        target.write_text('\n\nfn f() { println!("Herdr popup"); }')
        source = dict(file="src/table.rs", line=1, source="Herdr popup")
        entries = dict(printed=[dict(sources=[source.copy()]), dict(sources=[source.copy()])], unprinted=[], unstaged=[])
        allowlist.write_text(_module.dumped(entries))
        _module.relocate(allowlist, scan(root), root)
        assert [entry["sources"][0]["line"] for entry in json.loads(allowlist.read_text())["printed"]] == [3, 3]
        target.unlink()
        print("shared printed source pins relocate together")
        (root / "src/lib.rs").write_text('#[cfg(test)]\n#[path = "actual_tests.rs"]\nmod tests;\n#[cfg(test)] mod nested;\n')
        (root / "src/actual_tests.rs").write_text('fn f() { println!("Herdr popup"); }')
        (root / "src/nested.rs").write_text('fn f() { println!("Herdr popup"); }')
        (root / "scripts/doc.py").write_text('"""Herdr module documentation."""\ndef f():\n    """Herdr function documentation."""\n')
        (root / "src/rex_ui/module.lua").write_text('-- Herdr popup\n--[=[Herdr popup]=]\n')
        assert scan(root) == [], scan(root)
        print(f"{len(cases)} mutations rejected; declared test modules, docstrings and Lua comments excluded")


if __name__ == "__main__":
    main()
