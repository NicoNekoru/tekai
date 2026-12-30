import assert from "node:assert/strict";
import test from "node:test";
import { parseBuildReport, parseFormatReport, parseLintReport, parseMagicRoot, parseWatchEvent } from "../protocol";

test("parses Tekai lint diagnostics", () => {
  const report = parseLintReport(JSON.stringify({
    diagnostics: [{
      path: "paper.tex",
      line: 3,
      column: 7,
      severity: "warning",
      rule: "math/inline-dollar",
      message: "prefer \\( ... \\)",
      help: null,
    }],
    error_count: 0,
    warning_count: 1,
  }));
  assert.equal(report.diagnostics[0].line, 3);
  assert.equal(report.diagnostics[0].rule, "math/inline-dollar");
});

test("parses build reports", () => {
  const report = parseBuildReport('{"pdf_path":"build/main.pdf","elapsed_ms":12.5,"skipped":false}');
  assert.equal(report.pdf_path, "build/main.pdf");
  assert.equal(report.elapsed_ms, 12.5);
});

test("finds TeX root magic comments", () => {
  assert.equal(parseMagicRoot("% !TEX root = ../main.tex\nChapter"), "../main.tex");
  assert.equal(parseMagicRoot("% !TeX root = 'paper.tex'"), "paper.tex");
});

test("reads the live event stream", () => {
  assert.deepEqual(parseWatchEvent('{"event":"build_started","kind":"exact"}'), { event: "started", kind: "exact" });
  assert.deepEqual(parseWatchEvent('{"event":"build_finished","kind":"fragment","ok":true,"superseded":false,"pdf_path":"/a b/main.pdf","elapsed_ms":8.5,"skipped":false}'),
    { event: "built", kind: "fragment", report: { pdf_path: "/a b/main.pdf", elapsed_ms: 8.5, skipped: false } });
  assert.deepEqual(parseWatchEvent('{"event":"build_finished","kind":"exact","ok":false,"superseded":true,"error":"changed"}'),
    { event: "failed", kind: "exact", superseded: true, error: "changed" });
});

test("ignores live events from a newer CLI but rejects other output", () => {
  assert.deepEqual(parseWatchEvent('{"event":"watching","main":"main.tex","root":"."}'), { event: "other" });
  assert.deepEqual(parseWatchEvent('{"event":"build_finished","kind":"something-new","ok":true}'), { event: "other" });
  assert.throws(() => parseWatchEvent("built main.pdf in 3ms"));
  assert.throws(() => parseWatchEvent('{"ok":true}'), /invalid live event/);
});

test("reads formatted text and rejects a report without it", () => {
  assert.deepEqual(parseFormatReport('{"formatted":"\\\\(x\\\\)\\n","fixes_applied":2}'), { formatted: "\\(x\\)\n", fixes: 2 });
  assert.throws(() => parseFormatReport('{"fixes_applied":0}'), /invalid format report/);
});
