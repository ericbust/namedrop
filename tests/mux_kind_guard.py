"""Enforce explicit host dispatch with lexical patterns and local type propagation.

This is not Rust type inference: return types across calls, macro expansion, and
arbitrary destructuring require compiler-aware analysis. Equality is separately
forbidden by MuxKind's trait contract and checked with real compiler probes.
"""
from itertools import product
from pathlib import Path
from words_literals import rust_tokens


def violations(source):
    tokens = [(v, line) for kind, v, line in rust_tokens(source) if kind != 'str']
    values = [v for v, _ in tokens]
    aliases = {'MuxKind'}
    variants = set()
    # Imports may be grouped, qualified, renamed, or globbed.
    for i, value in enumerate(values):
        if value == 'MuxKind' and values[i + 1:i + 2] == ['as']:
            aliases.add(values[i + 2])
    for i, value in enumerate(values):
        if value != 'use':
            continue
        end = next((j for j in range(i + 1, len(values)) if values[j] == ';'), len(values))
        imported = values[i + 1:end]
        for j, token in enumerate(imported):
            if token not in aliases or imported[j + 1:j + 3] != [':', ':']:
                continue
            suffix = imported[j + 3:]
            if '*' in suffix:
                variants.update(('Herdr', 'Rex', 'Hc'))
            for k, item in enumerate(suffix):
                if item in ('Herdr', 'Rex', 'Hc'):
                    variants.add(suffix[k + 2] if suffix[k + 1:k + 2] == ['as'] else item)
    if any(values[i] == 'impl' and any(v in aliases for v in values[i + 1:i + 4]) for i in range(len(values))):
        aliases.add('Self')

    def has_kind(seq):
        return any(v in variants or (v in aliases and seq[i + 1:i + 3] == [':', ':'])
                   for i, v in enumerate(seq))

    def split_pattern(seq, separator):
        parts, start, depth = [], 0, 0
        for i, value in enumerate(seq):
            if value in ('(', '[', '{'):
                depth += 1
            elif value in (')', ']', '}'):
                depth -= 1
            elif value == separator and depth == 0:
                parts.append(seq[start:i])
                start = i + 1
        parts.append(seq[start:])
        return parts

    def pattern_alternatives(seq, path=()):
        alternatives = split_pattern(seq, '|')
        if len(alternatives) > 1:
            return [arm for part in alternatives if part
                    for arm in pattern_alternatives(part, path)]
        if seq[:1] == ['&']:
            return pattern_alternatives(seq[1:], path)
        binding = split_pattern(seq, '@')
        if len(binding) > 1:
            return pattern_alternatives(binding[-1], path)
        opening = next((i for i, value in enumerate(seq) if value in ('(', '{')), None)
        if opening is not None and seq[-1:] == [{'(': ')', '{': '}'}[seq[opening]]]:
            constructor = ''.join(seq[:opening])
            fields = split_pattern(seq[opening + 1:-1], ',')
            if not constructor and len(fields) == 1:
                return pattern_alternatives(fields[0], path)
            children = []
            for i, field in enumerate(fields):
                if not field or field == ['.', '.']:
                    continue
                if seq[opening] == '{':
                    colon = next((j for j, value in enumerate(field)
                                  if value == ':' and field[j - 1:j] != [':']
                                  and field[j + 1:j + 2] != [':']), None)
                    name = field[0]
                    child = field[colon + 1:] if colon is not None else field
                    position = path + (constructor, name)
                else:
                    child = field
                    position = path + ((constructor,) if constructor else ()) + (i,)
                children.append(pattern_alternatives(child, position))
            return [dict(item for child in choice for item in child.items())
                    for choice in product(*children)]
        return [{path: seq}]

    def explicit_at(arm, path):
        if has_kind(arm.get(path, [])):
            return True
        for i, constructor in enumerate(path):
            sibling = arm.get(path[:i], [])
            if constructor == 'Some' and sibling == ['None']:
                return True
            if constructor in ('Ok', 'Err'):
                other = 'Err' if constructor == 'Ok' else 'Ok'
                if any(position[:i + 1] == path[:i] + (other,) for position in arm):
                    return True
        return False

    pairs = {}
    stack = []
    for i, value in enumerate(values):
        if value in ('(', '[', '{'):
            stack.append(i)
        elif value in (')', ']', '}') and stack:
            pairs[stack.pop()] = i

    def typed_bindings(sequence):
        bindings = {}
        for n, token in enumerate(sequence):
            if token != ':' or n == 0 or sequence[n - 1] == ':' or sequence[n + 1:n + 2] == [':']:
                continue
            end = next((j for j in range(n + 1, len(sequence)) if sequence[j] in (',', '=')), len(sequence))
            bindings[sequence[n - 1]] = any(v in aliases for v in sequence[n + 1:end])
        return bindings

    kind_impls = []
    for i, value in enumerate(values):
        if value == 'impl':
            body = next((j for j in range(i + 1, len(values)) if values[j] == '{'), None)
            if body is not None and body in pairs and any(v in aliases - {'Self'} for v in values[i + 1:body]):
                kind_impls.append((body, pairs[body]))

    functions = []
    for i, value in enumerate(values):
        if value != 'fn':
            continue
        args = next((j for j in range(i + 1, len(values)) if values[j] in ('(', ';', '{')), None)
        if args is None or values[args] != '(' or args not in pairs:
            continue
        body = next((j for j in range(pairs[args] + 1, len(values)) if values[j] in ('{', ';')), None)
        if body is not None and values[body] == '{' and body in pairs:
            parameters = typed_bindings(values[args + 1:pairs[args]])
            if 'self' in values[args + 1:pairs[args]] and any(a < i < b for a, b in kind_impls):
                parameters['self'] = True
            functions.append((body, pairs[body], parameters))

    def typed_scrutinee(index, expression, literals_only=False):
        names = [v for v in expression if v not in ('&', '(', ')', '{', '}')]
        if len(names) != 1:
            return False
        contexts = [f for f in functions if f[0] < index < f[1]]
        start, end, parameters = max(contexts, key=lambda f: f[0], default=(-1, len(values), {}))
        bindings = {} if literals_only else parameters.copy()
        for j in range(start + 1, index):
            if values[j] != 'let':
                continue
            scope = max((a for a, b in pairs.items() if values[a] == '{' and a < j < b), default=start)
            if pairs.get(scope, len(values)) < index:
                continue
            stop = next((k for k in range(j + 1, index) if values[k] in ('=', ';')), index)
            pattern = values[j + 1:stop]
            if pattern and pattern[0] == 'mut':
                pattern = pattern[1:]
            if pattern:
                annotations = typed_bindings(pattern)
                if pattern[0] in annotations and not literals_only:
                    bindings[pattern[0]] = annotations[pattern[0]]
                    continue
                finish = next((k for k in range(stop + 1, index) if values[k] == ';'), index)
                initializer = [v for v in values[stop + 1:finish] if v not in ('&', 'mut', '(', ')', '{', '}')]
                alias = len(initializer) == 1 and bindings.get(initializer[0], False)
                constructor = (len(initializer) == 1 and initializer[0] in variants) or (
                    len(initializer) >= 4 and initializer[-1] in ('Herdr', 'Rex', 'Hc')
                    and initializer[-4] in aliases and initializer[-3:-1] == [':', ':']
                    and all(v == ':' or v.isidentifier() for v in initializer)
                )
                bindings[pattern[0]] = alias or constructor
        return bindings.get(names[0], False)

    found = set()
    full_tokens = list(rust_tokens(source))
    full_values = [v for _, v, _ in full_tokens]
    for i, (token_kind, value, line) in enumerate(full_tokens):
        if value not in ('=', '!') or full_values[i + 1:i + 2] != ['=']:
            continue
        left_start = max((j + 1 for j in range(i) if full_values[j] in (';', '{', '}', '=', '>')), default=0)
        right_end = next((j for j in range(i + 2, len(full_values)) if full_values[j] in (';', '{', '}', '=', '>')), len(full_values))
        left = full_values[left_start:i]
        right = full_values[i + 2:right_end]
        word_call = lambda seq: any(seq[j:j + 4] == ['.', 'word', '(', ')'] for j in range(len(seq)))
        string_side = lambda seq: any(kind == 'str' for kind, _, _ in seq)
        if ((word_call(left) and string_side(full_tokens[i + 2:i + 3]))
                or (word_call(right) and string_side(full_tokens[max(0, i - 1):i]))):
            found.add(line)
        # Compare complete discriminant calls, including qualified paths and aliases.
        def discriminant_call(seq):
            return any(v == 'discriminant' and seq[j + 1:j + 2] == ['('] for j, v in enumerate(seq))
        if discriminant_call(left) and discriminant_call(right):
            found.add(line)
    for i, (value, line) in enumerate(tokens):
        if value == 'same_kind' and values[i + 1:i + 2] == ['('] and i + 1 in pairs:
            arguments = split_pattern(values[i + 2:pairs[i + 1]], ',')
            # Include a method receiver, which can itself be a literal or local alias.
            if values[i - 1:i] == ['.']:
                start = max((j + 1 for j in range(i - 1)
                             if values[j] in (';', '{', '}', '=', ',', '(')), default=0)
                arguments.append(values[start:i - 1])
            if any(has_kind(argument) or typed_scrutinee(i, argument, literals_only=True)
                   for argument in arguments):
                found.add(line)
        if values[i:i + 2] == ['matches', '!'] and i + 2 in pairs:
            if has_kind(values[i + 3:pairs[i + 2]]):
                found.add(line)
        if value == 'let':
            end = next((j for j in range(i + 1, len(values)) if values[j] in ('=', ';')), len(values))
            if has_kind(values[i + 1:end]):
                found.add(line)
        if value == 'match':
            start = next((j for j in range(i + 1, len(values)) if values[j] == '{'), None)
            while start is not None and start in pairs:
                cursor = start + 1
                while cursor < pairs[start] and values[cursor:cursor + 2] != ['=', '>']:
                    cursor = pairs.get(cursor, cursor) + 1
                if cursor < pairs[start]:
                    break
                following = next((j for j in range(pairs[start] + 1, len(values)) if values[j] in ('{', ';', '}')), None)
                start = following if following is not None and values[following] == '{' else None
            if start is None or start not in pairs:
                continue
            # Keep only arm patterns, skipping nested arm expressions entirely.
            arms, cursor = [], start + 1
            while cursor < pairs[start]:
                arrow = cursor
                while arrow < pairs[start] and values[arrow:arrow + 2] != ['=', '>']:
                    arrow = pairs.get(arrow, arrow) + 1
                if arrow == pairs[start]:
                    break
                pattern = values[cursor:arrow]
                if 'if' in pattern:
                    pattern = pattern[:pattern.index('if')]
                arms.append(pattern)
                cursor = arrow + 2
                while cursor < pairs[start] and values[cursor] != ',':
                    if values[cursor] == '{':
                        cursor = pairs[cursor] + 1
                        break
                    cursor = pairs.get(cursor, cursor) + 1
                if values[cursor:cursor + 1] == [',']:
                    cursor += 1
            scrutinee = values[i + 1:start]
            endpoint_kind = 'endpoint' in scrutinee and scrutinee[-2:] == ['.', 'kind']
            if endpoint_kind or typed_scrutinee(i, scrutinee) or any(has_kind(arm) for arm in arms):
                alternatives = [alternative for arm in arms
                                for alternative in pattern_alternatives(arm)]
                kind_paths = {path for arm in alternatives
                              for path, pattern in arm.items() if has_kind(pattern)}
                if not kind_paths or any(not explicit_at(arm, path)
                                         for arm in alternatives for path in kind_paths):
                    found.add(line)
    return sorted(found)


def check_fixtures():
    rejected = (
        'std::mem::discriminant(&kind) == std::mem::discriminant(&MuxKind::Rex)',
        'kind.word() == "rex"',
        '"rex" == kind.word()',
        'match pair { (MuxKind::Rex, _) => 1, _ => 2 }',
        'match kind { Some(MuxKind::Rex) => 1, Some(_) => 2, None => 3 }',
        'use MuxKind::*; matches!(kind, Rex)',
        'use namedrop::mux::{Endpoint, ScreenRequest, MuxRead, MuxAct, MuxInput, MuxKind::*}; fn f(kind: MuxKind) -> bool { matches!(kind, Rex) }',
        'use MuxKind as K; matches!(kind, K::Rex)',
        'use MuxKind::{Rex as R}; matches!(kind, R)',
        'if let MuxKind::Rex = kind { a() } else { b() }',
        'let MuxKind::Rex = kind else { return };',
        'use MuxKind::*; if let Rex = kind { a() } else { b() }',
        'use MuxKind as K; let K::Rex = kind else { return };',
        'impl MuxKind { fn f(self) { let Self::Rex = self else { return }; } }',
        'match kind { MuxKind::Rex => a(), _ => b() }',
        'match {kind} { MuxKind::Rex => false, _ => true }',
        'match if ready { kind } else { other } { MuxKind::Rex => false, _ => true }',
        'fn f(kind: MuxKind) { match {kind} { _ => true } }',
        'match endpoint.kind { _ => b() }',
        'fn f(kind: MuxKind) { match kind { _ => b() } }',
        'fn f(kind: &crate::mux::MuxKind) { match &kind { _ => b() } }',
        'fn f() { let kind: MuxKind = host(); match kind { _ => b() } }',
        'match mux.endpoint().kind { _ => b() }',
        'fn f(kind: MuxKind) { let other = kind; match other { _ => 1 } }',
        'fn f() { let other = MuxKind::Rex; match other { _ => 1 } }',
        'fn f(kind: MuxKind) { let other = &kind; let last = other; match last { _ => 1 } }',
        'use MuxKind as K; fn f() { let other = K::Rex; match other { _ => 1 } }',
        'use MuxKind::*; fn f() { let other = Rex; match other { _ => 1 } }',
        'impl MuxKind { fn f(self) { match self { _ => 1 } } }',
        'impl Probe for MuxKind { fn f(&self) { match self { _ => 1 } } }',
        'match kind { MuxKind::Rex => a(), other => b() }',
        'use MuxKind::*; match kind { Rex => a(), _ => b() }',
        'use MuxKind as K; match kind { K::Rex => a(), _ => b() }',
        'impl MuxKind { fn f(self) { matches!(self, Self::Rex); } }',
        'impl MuxKind { fn f(self) { match self { Self::Rex => a(), _ => b() } } }',
    )
    for source in rejected:
        assert violations(source), source
    for source in (
        'match pair { (MuxKind::Rex, _) => 1, (MuxKind::Herdr, _) => 2, (MuxKind::Hc, _) => 3 }',
        'match kind { Some(MuxKind::Rex) => 1, Some(MuxKind::Herdr) => 2, Some(MuxKind::Hc) => 3, None => 4 }',
        'match kind { MuxKind::Herdr => 1, MuxKind::Rex => 2, MuxKind::Hc => 3 }',
        'match kind { MuxKind::Herdr => { match other { _ => 1 } }, MuxKind::Rex | MuxKind::Hc => 2 }',
        '// matches!(kind, MuxKind::Rex)\nlet s = "if let MuxKind::Rex = kind";',
        'match value { Other::Rex => 1, _ => 2 }',
        'let x = kind.word(); value == "rex";',
        'let x = std::mem::discriminant(&kind); a == b; let y = std::mem::discriminant(&other);',
        'fn a(kind: MuxKind) {} fn b(kind: String) { match kind { _ => 1 } }',
        'impl MuxKind {} impl Other { fn f(self) { match self { _ => 1 } } }',
        'fn f(kind: MuxKind) { let other = kind; let other = text(); match other { _ => 1 } }',
        'fn a(kind: MuxKind) { let kind: String = s(); match kind { _ => 1 } }',
        'fn a(kind: String) { { let kind: MuxKind = host(); } match kind { _ => 1 } }',
    ):
        assert not violations(source), source


if __name__ == '__main__':
    check_fixtures()
    failures = []
    for path in sorted(Path('src').rglob('*.rs')):
        if path.as_posix() == 'src/mux/model.rs':
            continue
        for line in violations(path.read_text()):
            failures.append(f'{path}:{line}: write an exhaustive match over MuxKind with deliberate Herdr, Rex, and Hc arms and no fallback patterns')
    assert not failures, '\n'.join(failures)
