import { ChildProcessWithoutNullStreams, spawn } from "node:child_process";
import { access, constants } from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";

export interface CommandResult {
  code: number | null;
  stdout: string;
  stderr: string;
}

/** A problem with the installation, not the document. It has its own remedy. */
export class InstallationError extends Error {
  constructor(message: string, readonly remedy: string, readonly remedyLabel: string) {
    super(message);
    this.name = "InstallationError";
  }
}

export function missingExecutable(executable: string): InstallationError {
  return new InstallationError(
    executable === "tekai" ? "The Tekai command-line tool is not installed." : `Tekai was not found at ${executable}.`,
    "brew install NicoNekoru/tap/tekai", "Copy Install Command");
}

/** Clap's message for a flag that an older CLI does not know. */
export function outdatedExecutable(stderr: string): InstallationError | undefined {
  return /unexpected argument '--(?:stdin-filepath|report-json)'/.test(stderr)
    ? new InstallationError("This feature needs a newer Tekai command-line tool.", "brew upgrade tekai", "Copy Upgrade Command")
    : undefined;
}

/**
 * Editors started from the Dock do not always inherit a shell's PATH. Look
 * where the documented installers put the default name before giving up.
 */
export async function findExecutable(configured: string, home = os.homedir()): Promise<string> {
  if (configured !== "tekai") { return configured; }
  const directories = [...(process.env.PATH ?? "").split(path.delimiter).filter(Boolean),
    "/opt/homebrew/bin", "/usr/local/bin", path.join(home, ".cargo", "bin")];
  for (const directory of directories) {
    const candidate = path.join(directory, configured);
    try { await access(candidate, constants.X_OK); return candidate; } catch { /* Try the next location. */ }
  }
  return configured;
}

export function runCommand(executable: string, args: string[], options: {
  cwd: string; input?: string; onStart?: (child: ChildProcessWithoutNullStreams) => void;
}): Promise<CommandResult> {
  return new Promise((resolve, reject) => {
    const child = spawn(executable, args, { cwd: options.cwd, env: process.env });
    options.onStart?.(child);
    const stdout: Buffer[] = [];
    const stderr: Buffer[] = [];
    // Join bytes before decoding. A chunk may end inside a character.
    child.stdout.on("data", (chunk: Buffer) => { stdout.push(chunk); });
    child.stderr.on("data", (chunk: Buffer) => { stderr.push(chunk); });
    child.on("error", (error: NodeJS.ErrnoException) => reject(error.code === "ENOENT" ? missingExecutable(executable) : error));
    child.on("close", (code) => resolve({ code, stdout: Buffer.concat(stdout).toString("utf8"), stderr: Buffer.concat(stderr).toString("utf8") }));
    // The command may exit before reading its input, which is reported above.
    child.stdin.on("error", () => {});
    child.stdin.end(options.input ?? "");
  });
}
