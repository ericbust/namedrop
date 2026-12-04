#[path = "support/binary.rs"]
mod binary;

#[test]
fn host_kind_branches_are_exhaustive() {
    let script = r#"
import sys
from pathlib import Path
sys.path.insert(0, str(Path.cwd() / 'tests'))
from words_literals import rust_tokens

def violations(source):
    tokens = [(value, line) for _, value, line in rust_tokens(source)]
    values = [value for value, _ in tokens]
    found = []
    for i, (value, line) in enumerate(tokens):
        if value in ('=', '!') and values[i + 1:i + 2] == ['=']:
            # Permit a qualified enum path on either side of the operator.
            j = i + 2
            while j + 2 < len(values) and values[j + 1:j + 3] == [':', ':']:
                if values[j] == 'MuxKind':
                    found.append(line)
                    break
                j += 3
            if i >= 4 and values[i - 4:i - 1] == ['MuxKind', ':', ':']:
                found.append(line)
        if values[i:i + 3] == ['matches', '!', '(']:
            depth, j = 1, i + 3
            while j < len(values) and depth:
                if values[j:j + 3] == ['MuxKind', ':', ':']:
                    found.append(line)
                    break
                depth += (values[j] == '(') - (values[j] == ')')
                j += 1
    return sorted(set(found))

for fixture in (
    'kind == MuxKind::Rex', 'kind != crate::mux::MuxKind::Herdr',
    'MuxKind::Rex == kind', 'kind == /* gap */ namedrop::mux::MuxKind::Hc',
    'matches!(endpoint.kind, MuxKind::Rex | MuxKind::Hc)',
):
    assert violations(fixture), fixture
assert not violations('match kind { MuxKind::Herdr => 1, MuxKind::Rex => 2, MuxKind::Hc => 3 }')
assert not violations('// kind == MuxKind::Rex\nlet s = "matches!(kind, MuxKind::Rex)";')
failures = []
for path in sorted(Path('src').rglob('*.rs')):
    if path.as_posix() == 'src/mux/model.rs':
        continue
    for line in violations(path.read_text()):
        failures.append(f'{path}:{line}: replace binary MuxKind dispatch with an exhaustive match containing a deliberate Hc arm')
assert not failures, '\n'.join(failures)
"#;
    let output = binary::command("python3")
        .args(["-B", "-I", "-c", script])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run the host-kind source guard");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
