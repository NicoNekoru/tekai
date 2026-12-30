import io
import json
from contextlib import redirect_stdout
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock

import benchmark_clean_paper as paper


def build_report():
    return dict(skipped=False, preamble_format_used=False, aux_preflight_used=False,
                tex_runs=1, pdf_tex_runs=1, bibliography_runs=1,
                passes=[dict(pdf_output=True, rerun_reasons=[], preamble_format_used=False,
                             tex_elapsed_ms=12)])


class PaperTests(unittest.TestCase):
    def test_rejects_skips_reuse_missing_bibliography_and_unfinished_passes(self):
        for key, value in [('skipped', True), ('preamble_format_used', True),
                           ('aux_preflight_used', True), ('pdf_tex_runs', 0),
                           ('bibliography_runs', 0), ('tex_runs', 0), ('passes', [])]:
            with self.subTest(key=key), self.assertRaises(paper.BenchmarkError):
                paper.validate_build({**build_report(), key: value})
        report = build_report()
        report['passes'][-1]['rerun_reasons'].append('citations-changed')
        with self.assertRaises(paper.BenchmarkError):
            paper.validate_build(report)

    def run_comparison(self, pages=50, changed=False):
        timer = Mock()
        builds = []

        def execute(command, cwd, env):
            if command[0] == 'pdfinfo':
                return dict(stdout=f'Pages:    {pages}\n')
            if command[0] == 'pdftotext':
                command[-1].write_text('changed' if changed and len(builds) == 2 else 'paper')
                return
            label = command[0]
            out = command[command.index('--out-dir') + 1]
            self.assertIn('--force', command)
            self.assertFalse(out.exists())
            self.assertFalse((cwd / 'main.aux').exists())
            (cwd / 'main.aux').touch()
            for kind in ('AUX', 'BIBTEX', 'FORMAT'):
                cache = Path(env[f'TEKAI_{kind}_CACHE'])
                self.assertFalse(list(cache.iterdir()))
                (cache / 'marker').touch()
            engine = Path(env['TEKAI_ENGINE_CACHE'])
            engine.mkdir(exist_ok=True)
            marker = engine / 'runtime'
            if marker.exists():
                self.assertEqual(marker.read_text(), label)
            builds.append((label, marker.exists()))
            marker.write_text(label)
            out.mkdir()
            (out / 'main.pdf').write_bytes(b'%PDF-1.5\n%%EOF')
            return dict(seconds=1 if label == 'baseline' else 0.75, stdout=json.dumps(build_report()))

        timer.execute.side_effect = execute
        with tempfile.TemporaryDirectory() as directory, redirect_stdout(io.StringIO()):
            root = Path(directory)
            source = root / 'source'
            source.mkdir()
            (source / 'main.tex').touch()
            rows = paper.compare(timer, root, dict(zip(paper.LABELS, paper.LABELS)), 2,
                                 dict(pdfinfo='pdfinfo', pdftotext='pdftotext'), source)
        return rows, builds

    def test_separate_runtime_per_role_and_fresh_documents(self):
        rows, builds = self.run_comparison()
        self.assertEqual(builds, [
            ('baseline', False), ('candidate', False), ('candidate', True), ('baseline', True),
            ('candidate', False), ('baseline', False), ('baseline', True), ('candidate', True)])
        for mode in paper.MODES:
            result = paper.summarize(rows, mode)
            self.assertEqual(result['median_ms'], dict(baseline=1000, candidate=750))
            self.assertEqual(result['median_paired_change_pct'], -25)
            self.assertEqual(result['reported_median_tex_total_ms'], dict(baseline=12, candidate=12))

    def test_rejects_incomplete_or_changed_outputs(self):
        with self.assertRaisesRegex(paper.BenchmarkError, '50 pages'):
            self.run_comparison(pages=49)
        with self.assertRaisesRegex(paper.BenchmarkError, 'text changed'):
            self.run_comparison(changed=True)
