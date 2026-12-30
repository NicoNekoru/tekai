import * as path from "node:path";
import * as vscode from "vscode";
import { FormatReport } from "./protocol";
import { minimalEdits } from "./textEdits";

export type FormatText = (document: vscode.TextDocument, text: string) => Promise<FormatReport>;

/** The extensions that Tekai's formatter and linter accept. */
export function isFormattable(document: vscode.TextDocument): boolean {
  return document.uri.scheme === "file" && [".tex", ".ltx", ".cls"].includes(path.extname(document.uri.fsPath).toLowerCase());
}

export async function formatEdits(document: vscode.TextDocument, format: FormatText): Promise<{ edits: vscode.TextEdit[]; fixes: number }> {
  const text = document.getText();
  const report = await format(document, text);
  const edits = minimalEdits(text, report.formatted).map((edit) => vscode.TextEdit.replace(
    new vscode.Range(edit.startLine, edit.startCharacter, edit.endLine, edit.endCharacter), edit.text));
  return { edits, fixes: report.fixes };
}

/** VS Code's own Format on Save would already run Tekai for this document. */
export function editorFormatsOnSave(document: vscode.TextDocument): boolean {
  const editor = vscode.workspace.getConfiguration("editor", document);
  return editor.get("formatOnSave", false) && editor.get<string | null>("defaultFormatter", null) === "tekai.tekai";
}
