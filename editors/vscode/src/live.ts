import { ChildProcessWithoutNullStreams, spawn } from "node:child_process";
import { lineReader } from "./lines";
import { missingExecutable, outdatedExecutable } from "./process";
import { parseWatchEvent, WatchEvent } from "./protocol";

export interface LiveListener {
  event(event: WatchEvent): void;
  log(text: string): void;
  /** The session ended without being asked to. */
  ended(error: Error): void;
}

/** Owns one `tekai watch` process from start until stop or failure. */
export class LiveSession {
  private child: ChildProcessWithoutNullStreams | undefined;

  constructor(readonly main: string, readonly cwd: string, executable: string, args: string[], private readonly listener: LiveListener) {
    const child = spawn(executable, args, { cwd, env: process.env });
    this.child = child;
    let stderr = "";
    // Every callback checks ownership, so a stopped session stays silent even
    // while its last output is still arriving.
    const active = () => this.child === child;
    child.stdout.on("data", lineReader((line) => {
      if (!active()) { return; }
      try { this.listener.event(parseWatchEvent(line)); }
      catch (error) { this.listener.log(`Ignored a live event: ${String(error)}\n${line}\n`); }
    }));
    child.stderr.on("data", (chunk: Buffer) => {
      if (!active()) { return; }
      const text = chunk.toString("utf8");
      stderr = (stderr + text).slice(-4000);
      this.listener.log(text);
    });
    child.on("error", (error: NodeJS.ErrnoException) => {
      if (!active()) { return; }
      this.child = undefined;
      this.listener.ended(error.code === "ENOENT" ? missingExecutable(executable) : error);
    });
    child.on("close", (code) => {
      if (!active()) { return; }
      this.child = undefined;
      const detail = stderr.trim().split(/\r?\n/).pop()?.replace(/^Error:\s*/, "");
      this.listener.ended(outdatedExecutable(stderr) ?? new Error(`Live stopped (exit ${code ?? "signal"}).${detail ? ` ${detail}` : ""}`));
    });
  }

  stop(): void {
    const child = this.child;
    this.child = undefined;
    child?.kill();
  }
}
