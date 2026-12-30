import assert from "node:assert/strict";
import test from "node:test";
import { describeStatus, formatDuration, StatusState } from "../status";

const idle: StatusState = { live: false, lint: { errors: 0, warnings: 0 } };

test("Live shows how long the last update took", () => {
  assert.equal(describeStatus({ ...idle, live: true }).text, "$(circle-filled) Live");
  assert.equal(describeStatus({ ...idle, live: true, elapsedMs: 812 }).text, "$(circle-filled) Live 0.8 s");
});

test("a failed build outranks everything except work in progress", () => {
  const failed: StatusState = { ...idle, live: true, lint: { errors: 1, warnings: 2 }, failure: { summary: "Undefined control sequence.", location: "intro.tex:12" } };
  const view = describeStatus(failed);
  assert.equal(view.text, "$(error) PDF not updated intro.tex:12");
  assert.equal(view.tone, "error");
  assert.match(view.summary, /last good build\. Undefined control sequence\. 1 lint error, 2 lint warnings\./);
  assert.equal(describeStatus({ ...failed, busy: "live" }).tone, "normal", "the next save may already fix it");
});

test("lint counts stay in the tooltip and never look like a build failure", () => {
  const view = describeStatus({ ...idle, live: true, lint: { errors: 0, warnings: 1 } });
  assert.equal(view.text, "$(circle-filled) Live");
  assert.equal(view.tone, "normal");
  assert.match(view.summary, /1 lint warning\./);
});

test("durations stay short enough to read at a glance", () => {
  assert.deepEqual([0.4, 2.7, 99.6, 812, 2540, 12_400].map(formatDuration), ["<1 ms", "3 ms", "100 ms", "0.8 s", "2.5 s", "12 s"]);
});
