export interface LineEdit {
  startLine: number;
  startCharacter: number;
  endLine: number;
  endCharacter: number;
  text: string;
}

/** Shrink a replacement to the characters that differ. */
function trimmed(before: string, after: string): { start: number; end: number; text: string } {
  const limit = Math.min(before.length, after.length);
  let start = 0;
  while (start < limit && before[start] === after[start]) { start++; }
  let end = 0;
  while (end < limit - start && before[before.length - 1 - end] === after[after.length - 1 - end]) { end++; }
  return { start, end: before.length - end, text: after.slice(start, after.length - end) };
}

/**
 * Turn a formatted document into the smallest edits that produce it.
 *
 * Replacing the whole text would move the cursor, folds, and breakpoints on
 * every save. Tekai's safe fixes never add or remove lines, so each changed
 * line becomes one small edit. Any other change becomes one enclosing edit.
 */
export function minimalEdits(before: string, after: string): LineEdit[] {
  if (before === after) { return []; }
  const oldLines = before.split("\n");
  const newLines = after.split("\n");
  if (oldLines.length === newLines.length) {
    return oldLines.flatMap((line, index) => {
      // Editors keep "\r" out of a line's columns, so never place an edit in it.
      const old = line.replace(/\r$/, "");
      const next = newLines[index].replace(/\r$/, "");
      if (old === next) { return []; }
      const change = trimmed(old, next);
      return [{ startLine: index, startCharacter: change.start, endLine: index, endCharacter: change.end, text: change.text }];
    });
  }
  const limit = Math.min(oldLines.length, newLines.length);
  let first = 0;
  while (first < limit && oldLines[first] === newLines[first]) { first++; }
  let last = 0;
  while (last < limit - first && oldLines[oldLines.length - 1 - last] === newLines[newLines.length - 1 - last]) { last++; }
  // Whole lines, with the newline taken from whichever side still has one.
  const endOld = oldLines.length - last;
  const endNew = newLines.length - last;
  if (last > 0) {
    const text = newLines.slice(first, endNew).map((line) => `${line}\n`).join("");
    return [{ startLine: first, startCharacter: 0, endLine: endOld, endCharacter: 0, text }];
  }
  const start = Math.max(0, first - 1);
  const lastLine = oldLines[oldLines.length - 1];
  return [{
    startLine: start, startCharacter: 0, endLine: oldLines.length - 1, endCharacter: lastLine.length,
    text: newLines.slice(start).join("\n"),
  }];
}
