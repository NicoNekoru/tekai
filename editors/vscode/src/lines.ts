import { StringDecoder } from "node:string_decoder";

/** Split a byte stream into complete lines, keeping split characters intact. */
export function lineReader(onLine: (line: string) => void): (chunk: Buffer) => void {
  const decoder = new StringDecoder("utf8");
  let rest = "";
  return (chunk) => {
    const lines = (rest + decoder.write(chunk)).split(/\r?\n/);
    rest = lines.pop() ?? "";
    for (const line of lines) { if (line) { onLine(line); } }
  };
}
