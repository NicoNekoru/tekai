#!/usr/bin/env python3
"""Compare fresh 50-page LeJEPA builds, with and without TeX installation.

The timer covers the entire CLI process, including startup, BibTeX, convergence
and PDF generation. Copying sources, verifying the PDF and cleanup are untimed.
Neither mode flushes the operating system's file cache. Timings are advisory.
"""

import argparse
from contextlib import closing
import json
from pathlib import Path
import re
import shutil
from statistics import median
import tempfile
import time

from benchmark_runtime import (LABELS, REPO, BenchmarkError, Supervisor, atomic_text,
                               check_pdf, executable_sha256, fixture_sha256,
                               isolated_environment, paired_order)

PAPER = REPO / 'examples' / 'arXiv-2511.08544v3'
MODES = ('empty', 'installed')


def validate_build(report):
    passes = report['passes']
    if (report['skipped'] is not False or report['aux_preflight_used'] is not False
            or report['preamble_format_used'] is not False or not passes
            or report['tex_runs'] != len(passes) or report['pdf_tex_runs'] < 1
            or report['bibliography_runs'] < 1 or passes[-1]['pdf_output'] is not True
            or passes[-1]['rerun_reasons'] or any(p['preamble_format_used'] for p in passes)):
        raise BenchmarkError('Expected a fresh, converged LeJEPA PDF and bibliography')


def measure(timer, root, binary, source, engine, poppler):
    with tempfile.TemporaryDirectory(dir=root) as directory:
        work = Path(directory)
        env = isolated_environment(work)
        if engine is not None:
            env['TEKAI_ENGINE_CACHE'] = str(engine)
        project = shutil.copytree(source, work / 'src')
        out = work / 'out'
        result = timer.execute([binary, 'build', 'main.tex', '--out-dir', out,
                                '--force', '--report-json'], project, env)
        report = json.loads(result['stdout'])
        validate_build(report)
        pdf = out / 'main.pdf'
        check_pdf(pdf)
        info = timer.execute([poppler['pdfinfo'], pdf], project, env)['stdout']
        if not re.search(r'^Pages:\s+50\s*$', info, re.MULTILINE):
            raise BenchmarkError('Expected exactly 50 pages')
        text = work / 'paper.txt'
        timer.execute([poppler['pdftotext'], pdf, text], project, env)
        if not text.read_bytes().strip():
            raise BenchmarkError('LeJEPA produced empty text')
        return {'wall_ms': 1000 * result['seconds'], 'text_sha256': executable_sha256(text),
                'tex_runs': report['tex_runs'], 'bibliography_runs': report['bibliography_runs'],
                'tex_pass_ms': [p['tex_elapsed_ms'] for p in report['passes']]}


def compare(timer, root, binaries, pairs, poppler, source=PAPER):
    # Retain only the bundled distribution and raw engine format from the
    # first empty-cache run of each binary. No document state survives.
    installed = {label: root / label for label in LABELS}
    rows = []
    for pair in range(pairs):
        for index, mode in enumerate(MODES):
            for label in paired_order(pair, index):
                engine = installed[label] if mode == 'installed' or pair == 0 else None
                sample = measure(timer, root, binaries[label], source, engine, poppler)
                if rows and sample['text_sha256'] != rows[0]['text_sha256']:
                    raise BenchmarkError('LeJEPA text changed between builds')
                rows.append(dict(sample, mode=mode, pair=pair, label=label))
                print(f"{mode} {pair + 1} {label} {sample['wall_ms']:.2f} ms", flush=True)
    return rows


def summarize(rows, mode):
    times = {label: [row['wall_ms'] for row in rows
                     if row['label'] == label and row['mode'] == mode] for label in LABELS}
    ratios = [c / b for b, c in zip(times['baseline'], times['candidate'], strict=True)]
    # Keep engine-reported pass durations separate from parent wall time.
    tex = {label: [sum(row['tex_pass_ms']) for row in rows
                   if row['label'] == label and row['mode'] == mode] for label in LABELS}
    return {'median_ms': {label: median(values) for label, values in times.items()},
            'reported_median_tex_total_ms': {label: median(values) for label, values in tex.items()},
            'median_paired_change_pct': 100 * (median(ratios) - 1)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for label in LABELS:
        parser.add_argument('--' + label, type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--pairs', type=int, choices=(2, 4, 6, 8), default=6)
    args = parser.parse_args()
    binaries = {label: getattr(args, label).resolve(strict=True) for label in LABELS}
    poppler = {tool: shutil.which(tool) for tool in ('pdfinfo', 'pdftotext')}
    if not all(poppler.values()):
        parser.error('Poppler pdfinfo and pdftotext are required')
    report = {'paper': PAPER.name, 'source_sha256': fixture_sha256(PAPER),
              'binary_sha256': {k: executable_sha256(v) for k, v in binaries.items()}}
    with tempfile.TemporaryDirectory(prefix='tekai-paper-') as directory:
        root = Path(directory).resolve()
        with closing(Supervisor(root, 120, time.monotonic() + 840)) as timer:
            rows = compare(timer, root, binaries, args.pairs, poppler)
    report['samples'] = rows
    report['summary'] = {mode: summarize(rows, mode) for mode in MODES}
    atomic_text(args.output, json.dumps(report, indent=2, allow_nan=False) + '\n')
    print(json.dumps(report['summary'], indent=2))


if __name__ == '__main__':
    main()
