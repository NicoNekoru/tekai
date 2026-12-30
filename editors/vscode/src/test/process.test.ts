import assert from "node:assert/strict";
import { chmod, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import test from "node:test";
import { lineReader } from "../lines";
import { findExecutable, InstallationError, outdatedExecutable, runCommand } from "../process";

test("lines survive arbitrary chunk boundaries", () => {
  const source = Buffer.from("{\"error\":\"Café\"}\n\n{\"b\":2}\r\nrest");
  for (let size = 1; size <= source.length; size++) {
    const lines: string[] = [];
    const read = lineReader((line) => lines.push(line));
    for (let offset = 0; offset < source.length; offset += size) { read(source.subarray(offset, offset + size)); }
    assert.deepEqual(lines, ['{"error":"Café"}', '{"b":2}'], `chunks of ${size}`);
  }
});

test("passes text through standard input and returns all output", async () => {
  const text = "é".repeat(300_000);
  const result = await runCommand(process.execPath, ["-e", "process.stdin.pipe(process.stdout)"], { cwd: os.tmpdir(), input: text });
  assert.equal(result.code, 0);
  assert.equal(result.stdout, text);
});

test("a command that ignores its input is not an error", async () => {
  const result = await runCommand(process.execPath, ["-e", "process.exit(3)"], { cwd: os.tmpdir(), input: "x".repeat(1_000_000) });
  assert.equal(result.code, 3);
});

test("installation problems explain their remedy", async () => {
  await assert.rejects(runCommand("/nonexistent/tekai", [], { cwd: os.tmpdir() }), (error) => error instanceof InstallationError && /not found at/.test(error.message));
  assert.equal(outdatedExecutable("error: unexpected argument '--stdin-filepath' found")?.remedy, "brew upgrade tekai");
  assert.equal(outdatedExecutable("error: unexpected argument '--typo' found"), undefined);
});

test("finds a default install that is missing from the editor's PATH", async () => {
  const home = await mkdtemp(path.join(os.tmpdir(), "tekai-home-"));
  const previous = process.env.PATH;
  try {
    process.env.PATH = "";
    assert.equal(await findExecutable("/custom/tekai", home), "/custom/tekai", "an explicit path is never replaced");
    const installed = path.join(home, ".cargo", "bin", "tekai");
    await mkdir(path.dirname(installed), { recursive: true });
    await writeFile(installed, "");
    await chmod(installed, 0o755);
    const found = await findExecutable("tekai", home);
    assert(found === installed || /^\/(opt\/homebrew|usr\/local)\//.test(found), found);
  } finally {
    process.env.PATH = previous;
    await rm(home, { recursive: true, force: true });
  }
});
