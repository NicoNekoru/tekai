import assert from "node:assert/strict";
import test from "node:test";
import { LineEdit, minimalEdits } from "../textEdits";

/** Apply edits the way an editor does: all positions refer to the old text. */
function apply(before: string, edits: LineEdit[]): string {
  const lines = before.split("\n");
  const offset = (line: number, character: number) => lines.slice(0, line).reduce((sum, item) => sum + item.length + 1, 0) + character;
  let result = before;
  for (const edit of [...edits].reverse()) {
    result = result.slice(0, offset(edit.startLine, edit.startCharacter)) + edit.text + result.slice(offset(edit.endLine, edit.endCharacter));
  }
  return result;
}

test("unchanged text needs no edits", () => {
  assert.deepEqual(minimalEdits("a\nb\n", "a\nb\n"), []);
});

test("each changed line becomes one edit that covers only its difference", () => {
  const before = "\\begin{itemize}\r\n  \\item Café $x$ here\r\n\\end{itemize}\r\n";
  const after = "\\begin{itemize}\r\n\t\\item Café \\(x\\) here\r\n\\end{itemize}\r\n";
  const edits = minimalEdits(before, after);
  assert.equal(edits.length, 1);
  assert.equal(edits[0].startLine, 1);
  assert.equal(edits[0].endCharacter, "  \\item Café $x$".length, "the text after the change keeps its cursor");
  assert.equal(apply(before, edits), after);
});

test("repeated characters never make a line's edit overlap itself", () => {
  for (const [before, after] of [["aaa", "aa"], ["aa", "aaa"], ["$$x$$", "\\[x\\]"], ["    x", "\tx"], ["", "x"], ["x", ""]]) {
    assert.equal(apply(before, minimalEdits(before, after)), after, `${before} -> ${after}`);
  }
});

test("added and removed lines are replaced together", () => {
  const cases = ["", "a", "a\n", "a\nb", "a\nb\n", "a\nx\nb\n", "x\na\nb\n", "a\nb\nx", "\n\n", "b\na\n", "a\nb\nb\nb\n"];
  for (const before of cases) {
    for (const after of cases) {
      assert.equal(apply(before, minimalEdits(before, after)), after, JSON.stringify([before, after]));
    }
  }
});
