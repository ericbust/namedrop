"""Behavioral regressions for kind alternatives and nested pattern positions."""
import unittest

from mux_kind_guard import violations


class KindPatterns(unittest.TestCase):
    def test_rejects_fallback_alternatives_and_positions(self):
        for source in (
            'match kind { MuxKind::Rex => 1, MuxKind::Herdr | _ => 2 }',
            'match e { Endpoint { kind: MuxKind::Rex | _, .. } => 1 }',
            'match kind { MuxKind::Rex => 1, _k @ (MuxKind::Herdr | _) => 2 }',
            'match kind { Wrapper(MuxKind::Rex | _) => 1 }',
            'match kind { Ok(MuxKind::Rex | _) => 1 }',
            'match kind { Some(MuxKind::Rex) => 1, Some(MuxKind::Herdr | _) => 2, None => 3 }',
            'match pair { (MuxKind::Rex, _) => 1, (_, MuxKind::Rex) => 2 }',
            'match pair { (MuxKind::Rex | _, _) => 1 }',
            'match kind { MuxKind::Rex | rest => 1 }',
            'match pair { (Some(MuxKind::Rex), _) => 1, (Some(_), MuxKind::Rex) => 2, (None, _) => 3 }',
        ):
            with self.subTest(source=source):
                self.assertTrue(violations(source))

    def test_rejects_same_kind_literal(self):
        for source in (
            'kind.same_kind(MuxKind::Rex)',
            'MuxKind::Rex.same_kind(kind)',
            'use MuxKind as K; K::Hc.same_kind(kind)',
            'use MuxKind::*; Rex.same_kind(kind)',
            'MuxKind::same_kind(kind, MuxKind::Rex)',
            'fn f(kind: MuxKind) { let rex = MuxKind::Rex; kind.same_kind(rex); }',
            'let rex = MuxKind::Rex; kind.same_kind(rex)',
            'fn f(kind: MuxKind) { let rex: MuxKind = MuxKind::Rex; kind.same_kind(rex); }',
            'fn f(kind: MuxKind) { let rex = MuxKind::Rex; let other = rex; other.same_kind(kind); }',
            'kind.same_kind(crate::mux::MuxKind::Herdr)',
            'use MuxKind as K; kind.same_kind(K::Hc)',
            'use MuxKind::*; kind.same_kind(Rex)',
        ):
            with self.subTest(source=source):
                self.assertTrue(violations(source))

    def test_accepts_exhaustive_patterns_and_endpoint_comparisons(self):
        for source in (
            'match pair { (MuxKind::Rex, _) => 1, (MuxKind::Herdr | MuxKind::Hc, _) => 2 }',
            'match e { Endpoint { kind: MuxKind::Rex | MuxKind::Herdr | MuxKind::Hc, .. } => 1 }',
            'match kind { k @ (MuxKind::Rex | MuxKind::Herdr | MuxKind::Hc) => 1 }',
            'match kind { Wrapper(MuxKind::Rex | MuxKind::Herdr | MuxKind::Hc) => 1 }',
            'match kind { Ok(MuxKind::Rex | MuxKind::Herdr | MuxKind::Hc) => 1, Err(_) => 2 }',
            'match pair { (_, MuxKind::Rex) => 1, (_, MuxKind::Herdr | MuxKind::Hc) => 2 }',
            'match kind { Some(MuxKind::Rex | MuxKind::Herdr | MuxKind::Hc) => 1, None => 2 }',
            'match pair { (Some(MuxKind::Rex | MuxKind::Herdr | MuxKind::Hc), _) => 1, (None, _) => 2 }',
            'match pair { (MuxKind::Rex | MuxKind::Herdr | MuxKind::Hc, MuxKind::Rex | MuxKind::Herdr | MuxKind::Hc) => 1 }',
            'self.kind.same_kind(other.kind) && self.location == other.location',
            'fn f(kind: MuxKind, other: MuxKind) { kind.same_kind(other); }',
            'fn f(kind: MuxKind) { let rex = MuxKind::Rex; let rex = other.kind; kind.same_kind(rex); }',
            'a_kind.same_kind(*b_kind) && a_label == b_label && a_known == b_known',
            'a_kind.same_kind(*b_kind) && a_label == b_label && a_workspaces == b_workspaces',
        ):
            with self.subTest(source=source):
                self.assertFalse(violations(source))


if __name__ == '__main__':
    unittest.main()
