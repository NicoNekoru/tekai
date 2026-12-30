import { ChildProcessWithoutNullStreams } from "node:child_process";
import * as path from "node:path";
import * as vscode from "vscode";
import { absoluteReportedPath, BuildReport, FormatReport, LintReport, parseBuildReport, parseFormatReport, parseLintReport, WatchEvent } from "./protocol";
import { PdfPreview } from "./preview";
import { chooseMainDocument, commandCwd, rememberChosenRoots, resolveMainDocument } from "./root";
import { registerLanguageFeatures } from "./language";
import { hasSyncTeXMap, parseForwardSync, parseInverseSync, PdfPosition, runSyncTeX, SyncTeXError } from "./synctex";
import { findProjectConfig } from "./config";
import { parseTexErrors, TexError } from "./buildErrors";
import { allowWarningsOnce, CheckBlockedError, describeBlockedCheck, formatLintOutput, lintBlocksCheck } from "./checkResult";
import { editorFormatsOnSave, formatEdits, isFormattable } from "./format";
import { LiveSession } from "./live";
import { CommandResult, findExecutable, InstallationError, outdatedExecutable, runCommand } from "./process";
import { describeStatus, formatDuration, StatusState } from "./status";

function isTexDocument(document: vscode.TextDocument): boolean {
  const extension = path.extname(document.uri.fsPath).toLowerCase();
  return document.uri.scheme === "file" && [".tex", ".ltx", ".cls", ".sty"].includes(extension);
}

/** Remembered between windows. A switch stays where the user left it. */
const LIVE_KEY = "tekai.live";
const FORMAT_NOTICE_KEY = "tekai.formatNotice";
/** Cached builds finish in milliseconds. Do not flash a spinner for them. */
const BUSY_DELAY_MS = 150;

class TekaiController implements vscode.Disposable {
  private readonly output = vscode.window.createOutputChannel("Tekai");
  private readonly diagnostics = vscode.languages.createDiagnosticCollection("tekai");
  private readonly buildDiagnostics = vscode.languages.createDiagnosticCollection("tekai-build");
  private readonly preview: PdfPreview;
  private readonly statusItem = vscode.window.createStatusBarItem("tekai.status", vscode.StatusBarAlignment.Left, 10);
  private readonly status: StatusState = { live: false, lint: { errors: 0, warnings: 0 } };
  private busyTimer: ReturnType<typeof setTimeout> | undefined;
  private readonly subscriptions: vscode.Disposable[] = [];
  private readonly lintProcesses = new Map<string, ChildProcessWithoutNullStreams>();
  private readonly lintGenerations = new Map<string, number>();
  private nextLintGeneration = 0;
  private buildProcess: ChildProcessWithoutNullStreams | undefined;
  private live: LiveSession | undefined;
  private firstError: TexError | undefined;
  private lastPdf: vscode.Uri | undefined;
  private readonly pdfs = new Map<string, string>();
  private saving = false;
  /** Documents whose save just applied fixes, for the one-time notice. */
  private readonly tidied = new Map<string, number>();

  constructor(private readonly context: vscode.ExtensionContext) {
    this.preview = new PdfPreview(context.extensionUri, (pdf, point) => this.inverseSync(pdf, point), () => this.goToError(), (error) => this.reportError(error));
    rememberChosenRoots(context.workspaceState);
    for (const [main, pdf] of context.workspaceState.get<[string, string][]>("tekai.pdfs", [])) { this.pdfs.set(main, pdf); }
    this.statusItem.name = "Tekai";
    this.statusItem.command = "tekai.menu";
    this.renderStatus();

    this.registerCommand("tekai.menu", () => this.showMenu());
    this.registerCommand("tekai.lint", () => this.lintActive());
    this.registerCommand("tekai.lintWorkspace", () => this.lintWorkspace());
    this.registerCommand("tekai.format", () => this.formatActive());
    this.registerCommand("tekai.toggleFormatOnSave", () => this.toggleFormatOnSave());
    this.registerCommand("tekai.build", () => this.build(false));
    this.registerCommand("tekai.check", () => this.build(false, undefined, true, true));
    this.registerCommand("tekai.checkAllowWarnings", () => this.build(false, undefined, true, true, true));
    this.registerCommand("tekai.preview", () => this.build(true));
    this.registerCommand("tekai.watch", () => this.startLive());
    this.registerCommand("tekai.stop", () => this.stopLive());
    this.registerCommand("tekai.toggleWatch", () => this.live ? this.stopLive() : this.startLive());
    this.registerCommand("tekai.forwardSync", () => this.forwardSync());
    this.registerCommand("tekai.goToError", () => this.goToError());
    this.registerCommand("tekai.selectMain", () => this.selectMain());
    this.registerCommand("tekai.health", () => this.health());
    this.registerCommand("tekai.openPdf", () => this.openLastPdf());
    this.registerCommand("tekai.showOutput", () => this.output.show());

    this.subscriptions.push(
      vscode.workspace.onWillSaveTextDocument((event) => this.onWillSave(event)),
      vscode.workspace.onDidSaveTextDocument((document) => void this.onSave(document)),
      vscode.workspace.onDidOpenTextDocument((document) => {
        if (vscode.workspace.isTrusted && isTexDocument(document) && this.configuration(document.uri).get("lint.onOpen", true) && this.configuration(document.uri).get<string>("lint.run", "onSave") !== "manual") {
          this.background(this.lintDocument(document, false));
        }
      }),
      vscode.languages.onDidChangeDiagnostics(() => this.countProblems()),
      vscode.window.onDidChangeActiveTextEditor(() => this.renderStatus()),
      vscode.workspace.onDidGrantWorkspaceTrust(() => this.background(this.resumeLive())),
      this.output,
      this.diagnostics,
      this.buildDiagnostics,
      this.preview,
      this.statusItem,
      registerLanguageFeatures(context.extensionUri, (document, text) => this.formatText(document, text)),
    );
    context.subscriptions.push(this);

    const active = vscode.window.activeTextEditor?.document;
    if (vscode.workspace.isTrusted && active && isTexDocument(active) && this.configuration(active.uri).get("lint.onOpen", true) && this.configuration(active.uri).get<string>("lint.run", "onSave") !== "manual") {
      this.background(this.lintDocument(active, false));
    }
    this.background(this.resumeLive());
  }

  // Status ------------------------------------------------------------------

  private setStatus(change: Partial<StatusState>): void {
    clearTimeout(this.busyTimer);
    const starting = change.busy !== undefined && this.status.busy === undefined;
    Object.assign(this.status, change);
    if (starting) { this.busyTimer = setTimeout(() => this.renderStatus(), BUSY_DELAY_MS); }
    else { this.renderStatus(); }
  }

  private renderStatus(): void {
    const view = describeStatus(this.status);
    this.statusItem.text = view.text;
    this.statusItem.accessibilityInformation = { label: `Tekai. ${view.summary}`, role: "button" };
    this.statusItem.backgroundColor = view.tone === "error" ? new vscode.ThemeColor("statusBarItem.errorBackground") : undefined;
    const tooltip = new vscode.MarkdownString().appendText(view.summary);
    if (this.live) { tooltip.appendMarkdown("\n\n").appendText(`Main document: ${vscode.workspace.asRelativePath(this.live.main)}`); }
    tooltip.appendMarkdown("\n\n").appendText("Click for actions.");
    this.statusItem.tooltip = tooltip;
    const document = vscode.window.activeTextEditor?.document;
    // Stay visible while the PDF has focus, but not beside unrelated files.
    if (this.live || this.status.failure || !document || isTexDocument(document) || path.extname(document.fileName) === ".bib") { this.statusItem.show(); }
    else { this.statusItem.hide(); }
    void vscode.commands.executeCommand("setContext", "tekai.live", this.live !== undefined);
    void vscode.commands.executeCommand("setContext", "tekai.hasPdf", this.pdfs.size > 0);
  }

  private countProblems(): void {
    let errors = 0;
    let warnings = 0;
    this.diagnostics.forEach((_uri, entries) => {
      for (const entry of entries) { if (entry.severity === vscode.DiagnosticSeverity.Error) { errors++; } else { warnings++; } }
    });
    if (errors === this.status.lint.errors && warnings === this.status.lint.warnings) { return; }
    this.status.lint = { errors, warnings };
    if (!this.status.busy) { this.renderStatus(); }
  }

  private async showMenu(): Promise<void> {
    interface Action extends vscode.QuickPickItem { command?: string }
    const document = vscode.window.activeTextEditor?.document;
    const scope = document && isTexDocument(document) ? document.uri : this.live ? vscode.Uri.file(this.live.main) : undefined;
    const main = this.live?.main ?? (document && isTexDocument(document) ? (await resolveMainDocument(document, false))?.fsPath : undefined);
    const shortcut = (key: string) => process.platform === "darwin" ? `Cmd+Alt+${key}` : `Ctrl+Alt+${key}`;
    const formats = this.configuration(scope).get("format.onSave", true);
    const items: Action[] = [];
    if (this.status.failure) {
      items.push({ label: "$(error) Go to Error", description: this.status.failure.location, detail: this.status.failure.summary, command: this.firstError ? "tekai.goToError" : "tekai.showOutput" });
    }
    items.push(
      { label: this.live ? "$(circle-filled) Live is on" : "$(circle-outline) Live is off", description: shortcut("W"),
        detail: this.live ? "The PDF updates each time you save. Select to turn off." : "Select to open the PDF beside the source and update it each time you save.", command: "tekai.toggleWatch" },
      { label: "$(go-to-file) Show Cursor in PDF", description: shortcut("J"), command: "tekai.forwardSync" },
      { label: "$(tools) Build PDF", description: shortcut("B"), command: "tekai.build" },
      { label: "$(checklist) Check, Then Build", description: shortcut("C"), command: "tekai.check" },
      { label: "Settings", kind: vscode.QuickPickItemKind.Separator },
      { label: formats ? "$(check) Format on save is on" : "$(circle-slash) Format on save is off", detail: "Safe fixes only: indentation and math delimiters, using the rules in tekai.toml.", command: "tekai.toggleFormatOnSave" },
      { label: "$(file-code) Choose Main Document", description: main ? vscode.workspace.asRelativePath(main) : "not found", command: "tekai.selectMain" },
      { label: "$(output) Show Output", command: "tekai.showOutput" },
    );
    const choice = await vscode.window.showQuickPick(items, { title: "Tekai", placeHolder: describeStatus(this.status).summary });
    if (choice?.command) { await vscode.commands.executeCommand(choice.command); }
  }

  private async selectMain(): Promise<void> {
    const main = await chooseMainDocument(vscode.window.activeTextEditor?.document);
    if (main && this.live && this.live.main !== main.fsPath) { await this.startLive(main); }
  }

  // Formatting --------------------------------------------------------------

  private async formatText(document: vscode.TextDocument, text: string): Promise<FormatReport> {
    const cwd = vscode.workspace.getWorkspaceFolder(document.uri)?.uri.fsPath ?? path.dirname(document.uri.fsPath);
    const args = ["format", "--stdin-filepath", document.uri.fsPath, "--report-json", ...await this.configArgs(document.uri, cwd)];
    const result = await runCommand(await this.executable(document.uri), args, { cwd, input: text });
    if (result.code !== 0) {
      throw outdatedExecutable(result.stderr) ?? new Error(`Could not format ${path.basename(document.fileName)}. ${result.stderr.trim()}`);
    }
    return parseFormatReport(result.stdout);
  }

  private onWillSave(event: vscode.TextDocumentWillSaveEvent): void {
    const { document, reason } = event;
    // Timed auto save can fire in the middle of a word. VS Code's own Format
    // on Save skips it for the same reason.
    if (!vscode.workspace.isTrusted || reason === vscode.TextDocumentSaveReason.AfterDelay || !isFormattable(document)) { return; }
    if (!this.configuration(document.uri).get("format.onSave", true) || editorFormatsOnSave(document)) { return; }
    event.waitUntil(formatEdits(document, (target, text) => this.formatText(target, text)).then(({ edits, fixes }) => {
      if (edits.length) { this.tidied.set(document.uri.toString(), fixes); }
      return edits;
    }, (error) => {
      // A formatter must never stand between the user and a saved file.
      this.reportOnce("format", error);
      return [];
    }));
  }

  /** Say once per workspace that saving changes the source, and offer a way back. */
  private async explainFormatting(document: vscode.TextDocument): Promise<void> {
    const fixes = this.tidied.get(document.uri.toString());
    this.tidied.delete(document.uri.toString());
    if (!fixes || this.context.workspaceState.get(FORMAT_NOTICE_KEY, false)) { return; }
    await this.context.workspaceState.update(FORMAT_NOTICE_KEY, true);
    // A project file with rules in it is already a decision to use them.
    if ((await this.configArgs(document.uri, "")).length) { return; }
    const version = document.version;
    const undo = "Undo and Turn Off Here";
    const choice = await vscode.window.showInformationMessage(
      `Tekai tidied ${path.basename(document.fileName)} on save (${fixes} ${fixes === 1 ? "change" : "changes"} to indentation and math delimiters).`, "Keep", undo);
    if (choice !== undo) { return; }
    await this.configuration(document.uri).update("format.onSave", false, vscode.workspace.workspaceFolders ? vscode.ConfigurationTarget.Workspace : vscode.ConfigurationTarget.Global);
    if (document.version === version) {
      await vscode.window.showTextDocument(document);
      await vscode.commands.executeCommand("undo");
      await document.save();
    }
  }

  private async formatActive(): Promise<void> {
    const editor = vscode.window.activeTextEditor;
    if (!editor || !isFormattable(editor.document)) { throw new Error("Open a .tex, .ltx, or .cls file to format it."); }
    const { edits, fixes } = await formatEdits(editor.document, (document, text) => this.formatText(document, text));
    if (edits.length) {
      const change = new vscode.WorkspaceEdit();
      change.set(editor.document.uri, edits);
      await vscode.workspace.applyEdit(change);
    }
    vscode.window.setStatusBarMessage(edits.length ? `$(check) ${fixes} ${fixes === 1 ? "fix" : "fixes"} applied` : "$(check) Already formatted", 3000);
  }

  private async toggleFormatOnSave(): Promise<void> {
    const document = vscode.window.activeTextEditor?.document;
    const config = this.configuration(document?.uri);
    const enabled = !config.get("format.onSave", true);
    await config.update("format.onSave", enabled, vscode.workspace.workspaceFolders ? vscode.ConfigurationTarget.Workspace : vscode.ConfigurationTarget.Global);
    vscode.window.setStatusBarMessage(`$(check) Format on save is ${enabled ? "on" : "off"}`, 3000);
  }

  private registerCommand(name: string, callback: () => unknown): void {
    this.subscriptions.push(
      vscode.commands.registerCommand(name, async () => {
        try {
          if (!vscode.workspace.isTrusted) { throw new Error("Trust this workspace before running Tekai commands."); }
          await callback();
        } catch (error) {
          this.reportError(error);
          throw error;
        }
      }),
    );
  }

  private configuration(scope?: vscode.Uri): vscode.WorkspaceConfiguration {
    return vscode.workspace.getConfiguration("tekai", scope);
  }

  private executable(scope?: vscode.Uri): Promise<string> {
    return findExecutable(this.configuration(scope).get("executable", "tekai"));
  }

  private async configArgs(scope: vscode.Uri, cwd: string): Promise<string[]> {
    const configured = this.configuration(scope).get<string>("configFile", "").trim();
    const base = vscode.workspace.getWorkspaceFolder(scope)?.uri.fsPath ?? cwd;
    const filename = configured ? path.resolve(base, configured) : await findProjectConfig(path.dirname(scope.fsPath));
    return filename ? ["--config", filename] : [];
  }

  private async onSave(document: vscode.TextDocument): Promise<void> {
    if (!vscode.workspace.isTrusted) { return; }
    this.background(this.explainFormatting(document));
    if (path.basename(document.fileName) === "tekai.toml" && this.live) {
      // The watcher reads its settings once. Restart it instead of asking the
      // user to remember that.
      this.background(this.startLive(vscode.Uri.file(this.live.main), true));
    }
    if (this.saving) { return; }
    if (path.extname(document.fileName).toLowerCase() === ".toml") {
      // Config edits should clear obsolete Problems without requiring a window
      // reload or modifying every open source buffer. Manual lint stays manual.
      const documents = vscode.workspace.textDocuments.filter((item) => isTexDocument(item) && this.configuration(item.uri).get<string>("lint.run", "onSave") !== "manual");
      if (documents.length) { this.background(this.lintFiles(documents.map((item) => item.uri), false)); }
      return;
    }
    if (!isTexDocument(document)) { return; }
    if (this.configuration(document.uri).get("lint.run", "onSave") === "onSave") {
      this.background(this.lintDocument(document, false));
    }
    // Live already rebuilds on save, including for changes made elsewhere.
    if (!this.live && this.configuration(document.uri).get("build.onSave", false)) {
      this.background(this.build(false, document, false));
    }
  }

  private async lintActive(): Promise<void> {
    const document = vscode.window.activeTextEditor?.document;
    if (!document || !isTexDocument(document)) {
      throw new Error("Open a TeX file to lint it");
    }
    await this.lintDocument(document, true);
  }

  private async lintWorkspace(): Promise<void> {
    const document = vscode.window.activeTextEditor?.document;
    const folder = document ? vscode.workspace.getWorkspaceFolder(document.uri) : vscode.workspace.workspaceFolders?.[0];
    if (!folder) {
      throw new Error("Open a workspace before linting it");
    }
    this.diagnostics.clear();
    this.lintGenerations.clear();
    const files = await vscode.workspace.findFiles(new vscode.RelativePattern(folder, "**/*.{tex,ltx,cls,TEX,LTX,CLS}"), "**/{.git,target,build,.latexmk,.tekai}/**");
    await this.lintFiles(files, true);
  }

  private async lintDocument(document: vscode.TextDocument, revealErrors: boolean): Promise<void> {
    await this.lintFiles([document.uri], revealErrors);
  }

  private async lintFiles(files: vscode.Uri[], revealErrors: boolean): Promise<void> {
    if (!files.length) { return; }
    const generation = ++this.nextLintGeneration;
    for (const file of files) { this.lintGenerations.set(file.fsPath, generation); }
    const groups = new Map<string, { files: vscode.Uri[]; cwd: string; configArgs: string[] }>();
    for (const file of files) {
      const cwd = vscode.workspace.getWorkspaceFolder(file)?.uri.fsPath ?? path.dirname(file.fsPath);
      const configArgs = await this.configArgs(file, cwd);
      const key = JSON.stringify([this.configuration(file).get("executable", "tekai"), cwd, configArgs]);
      let group = groups.get(key);
      if (!group) { group = { files: [], cwd, configArgs }; groups.set(key, group); }
      group.files.push(file);
    }
    for (const group of groups.values()) {
      // Bound argv size for large workspaces while keeping one process per
      // config for ordinary projects. Never apply a parent's rules recursively
      // to files that have a nearer config of their own.
      for (let offset = 0; offset < group.files.length; offset += 100) {
        await this.runLint(group.files.slice(offset, offset + 100), group.cwd, group.configArgs, generation, revealErrors);
      }
    }
  }

  private async runLint(files: vscode.Uri[], cwd: string, configArgs: string[], generation: number, revealErrors: boolean): Promise<void> {
    files = files.filter((file) => this.lintGenerations.get(file.fsPath) === generation);
    if (!files.length) { return; }
    const scope = files[0];
    const key = JSON.stringify(files.map((file) => file.fsPath));
    this.lintProcesses.get(key)?.kill();
    const args = ["lint", ...files.map((file) => file.fsPath), "--report-json", ...configArgs];
    let started: ChildProcessWithoutNullStreams | undefined;
    const result = await this.runProcess(await this.executable(scope), args, cwd, (child) => {
      started = child;
      this.lintProcesses.set(key, child);
    });
    if (!started || this.lintProcesses.get(key) !== started) {
      return;
    }
    this.lintProcesses.delete(key);
    let report;
    try {
      report = parseLintReport(result.stdout);
    } catch (error) {
      if (result.code === null) {
        return;
      }
      this.output.appendLine(result.stderr || result.stdout);
      if (revealErrors) {
        this.output.show(true);
      }
      if (!result.stdout.trim() && result.code !== 0) { throw new Error("Tekai lint failed. See Tekai output for configuration or source-file errors."); }
      throw error;
    }

    const current = new Set(files.filter((file) => this.lintGenerations.get(file.fsPath) === generation).map((file) => file.fsPath));
    if (!current.size) { return; }
    for (const file of current) {
      this.diagnostics.delete(vscode.Uri.file(file));
      this.lintGenerations.delete(file);
    }
    const diagnostics = report.diagnostics.filter((item) => current.has(absoluteReportedPath(item.path, cwd)));
    if (revealErrors) {
      this.output.appendLine(formatLintOutput(report, cwd));
      if (diagnostics.length) { await vscode.commands.executeCommand("workbench.actions.view.problems"); }
    }
    this.applyDiagnostics({ diagnostics, error_count: diagnostics.filter((item) => item.severity === "error").length,
      warning_count: diagnostics.filter((item) => item.severity === "warning").length }, cwd);
  }

  private applyDiagnostics(report: LintReport, cwd: string): void {
    const grouped = new Map<string, vscode.Diagnostic[]>();
    for (const item of report.diagnostics) {
      const filename = absoluteReportedPath(item.path, cwd);
      const start = new vscode.Position(Math.max(0, item.line - 1), Math.max(0, item.column - 1));
      const diagnostic = new vscode.Diagnostic(
        new vscode.Range(start, start.translate(0, 1)),
        item.help ? `${item.message}\n${item.help}` : item.message,
        item.severity === "error" ? vscode.DiagnosticSeverity.Error : vscode.DiagnosticSeverity.Warning,
      );
      diagnostic.code = item.rule;
      diagnostic.source = "tekai";
      const entries = grouped.get(filename) ?? [];
      entries.push(diagnostic);
      grouped.set(filename, entries);
    }
    for (const [filename, entries] of grouped) {
      this.diagnostics.set(vscode.Uri.file(filename), entries);
    }
  }

  private async activeDocument(): Promise<vscode.TextDocument> {
    const document = vscode.window.activeTextEditor?.document;
    if (!document || !isTexDocument(document)) {
      throw new Error("Open a TeX file first");
    }
    return document;
  }

  private async build(
    fastPreview: boolean,
    sourceDocument?: vscode.TextDocument,
    interactive = true,
    check = false,
    permitWarningsOnce = false,
  ): Promise<void> {
    // Notification retries can outlive a workspace trust change.
    if (!vscode.workspace.isTrusted) { throw new Error("Trust this workspace before running Tekai commands."); }
    const document = sourceDocument ?? await this.activeDocument();
    const main = await resolveMainDocument(document, interactive);
    if (!main) {
      if (interactive) {
        throw new Error("Could not determine the root TeX file; set tekai.mainFile or add a % !TEX root comment");
      }
      return;
    }
    const cwd = commandCwd(main);
    const config = this.configuration(main);
    if (interactive) { await this.saveSources(main); }
    let args = [check ? "check" : "build", main.fsPath, "--report-json", ...await this.configArgs(main, cwd)];
    if (config.get("synctex.enabled", true)) { args.push("--synctex"); }
    if (fastPreview) {
      args.push("--once", "--fast");
      args.push(...config.get<string[]>("preview.extraArgs", []));
    } else if (check) {
      args.push(...config.get<string[]>("build.extraArgs", []), ...config.get<string[]>("check.extraArgs", []));
      // An explicit check owns the complete diagnostic set. Ignore any older lint jobs.
      for (const child of this.lintProcesses.values()) { child.kill(); }
      this.lintProcesses.clear();
      this.lintGenerations.clear();
    } else {
      args.push(...config.get<string[]>("build.extraArgs", []));
    }
    if (check && permitWarningsOnce) { args = allowWarningsOnce(args); }

    this.buildProcess?.kill();
    this.setStatus({ busy: check ? "check" : fastPreview ? "preview" : "build" });
    let started: ChildProcessWithoutNullStreams | undefined;
    let result: CommandResult;
    try {
      result = await this.runProcess(await this.executable(main), args, cwd, (child) => {
        started = child;
        this.buildProcess = child;
      });
    } catch (error) {
      this.setStatus({ busy: undefined });
      throw error;
    }
    if (!started || this.buildProcess !== started) {
      return;
    }
    this.buildProcess = undefined;
    this.clearFailure();
    this.output.append(result.stderr);
    this.output.appendLine(`Process exited with ${result.code === null ? "a signal" : `code ${result.code}`}.`);
    let lintReport: LintReport | undefined;
    if (check && result.stdout.trim()) {
      try { lintReport = parseLintReport(result.stdout); }
      catch {
        this.output.appendLine(result.stdout);
        this.output.show(true);
        this.setStatus({ busy: undefined, failure: { summary: "The check report was unreadable." } });
        throw new Error("Could not read the CLI check report. Its complete stdout and stderr are in Tekai output.");
      }
      this.output.appendLine(formatLintOutput(lintReport, cwd));
      for (const child of this.lintProcesses.values()) { child.kill(); }
      this.lintProcesses.clear();
      this.lintGenerations.clear();
      this.diagnostics.clear();
      this.applyDiagnostics(lintReport, cwd);
    }
    if (result.code !== 0) {
      if (check && result.code === 1 && lintReport && lintBlocksCheck(lintReport, args)) {
        const warningsOnly = lintReport.error_count === 0;
        this.setStatus({ busy: undefined, failure: { summary: "The check stopped at lint problems before compiling." } });
        if (interactive) { await vscode.commands.executeCommand("workbench.actions.view.problems"); }
        throw new CheckBlockedError(describeBlockedCheck(lintReport, cwd), warningsOnly,
          warningsOnly ? () => this.build(false, document, true, true, true) : undefined);
      }
      this.output.show(true);
      if (!check && result.stdout.trim()) { this.output.appendLine(result.stdout); }
      const detail = this.showFailure(main, result.stderr);
      throw new Error(`Tekai ${check ? "check" : fastPreview ? "preview" : "build"} failed (exit ${result.code ?? "signal"}). ${detail ? `${detail} ` : ""}See Problems and Tekai output.`);
    }
    let report;
    try { report = parseBuildReport(result.stdout); }
    catch {
      this.output.appendLine(result.stdout);
      this.output.show(true);
      this.setStatus({ busy: undefined, failure: { summary: "The build report was unreadable." } });
      throw new Error("The CLI exited successfully but returned an invalid build report. Its complete stdout and stderr are in Tekai output.");
    }
    this.recordBuild(main, cwd, report);
    this.output.appendLine(`${report.skipped ? "Cached" : "Built"} in ${formatDuration(report.elapsed_ms)}${this.lastPdf ? `: ${this.lastPdf.fsPath}` : ""}`);
    if (this.lastPdf && config.get(check ? "check.openOnSuccess" : fastPreview ? "preview.openAfterBuild" : "build.openAfterBuild", true)) {
      await this.showPdf(this.lastPdf, main);
    }
  }

  private recordBuild(main: vscode.Uri, cwd: string, report: BuildReport): void {
    if (report.pdf_path) {
      this.lastPdf = vscode.Uri.file(absoluteReportedPath(report.pdf_path, cwd));
      this.rememberPdf(main, this.lastPdf);
    }
    // Finding nothing to do says nothing about how long an update takes.
    this.setStatus({ busy: undefined, failure: undefined, ...(report.skipped ? {} : { elapsedMs: report.elapsed_ms }) });
  }

  /** Put TeX errors in Problems and return one line that says what went wrong. */
  private showFailure(main: vscode.Uri, message: string): string {
    const directory = path.dirname(main.fsPath);
    const errors = parseTexErrors(message, directory);
    const grouped = new Map<string, vscode.Diagnostic[]>();
    for (const error of errors) {
      const diagnostic = new vscode.Diagnostic(new vscode.Range(error.line - 1, 0, error.line - 1, 1000), error.message, vscode.DiagnosticSeverity.Error);
      diagnostic.source = "tekai";
      diagnostic.code = "tex/compile";
      const entries = grouped.get(error.file) ?? [];
      entries.push(diagnostic);
      grouped.set(error.file, entries);
    }
    for (const [file, entries] of grouped) { this.buildDiagnostics.set(vscode.Uri.file(file), entries); }
    this.firstError = errors[0];
    const location = this.firstError && `${path.relative(directory, this.firstError.file)}:${this.firstError.line}`;
    const summary = this.firstError?.message ?? message.trim().split(/\r?\n/)[0]?.replace(/^Error:\s*/, "") ?? "Unknown error.";
    this.setStatus({ busy: undefined, failure: { summary, location } });
    return location ? `${location}: ${summary}` : summary;
  }

  private clearFailure(): void {
    this.firstError = undefined;
    this.buildDiagnostics.clear();
  }

  private async goToError(): Promise<void> {
    if (!this.firstError) { this.output.show(true); return; }
    const document = await vscode.workspace.openTextDocument(vscode.Uri.file(this.firstError.file));
    await this.revealSource(document, new vscode.Position(this.firstError.line - 1, 0));
  }

  // Live --------------------------------------------------------------------

  /** Live is a switch. Turn it back on where it was on when the window closed. */
  private async resumeLive(): Promise<void> {
    const main = this.context.workspaceState.get<string>(LIVE_KEY);
    if (!main || this.live || !vscode.workspace.isTrusted) { return; }
    try { await vscode.workspace.fs.stat(vscode.Uri.file(main)); }
    catch { await this.context.workspaceState.update(LIVE_KEY, undefined); return; }
    await this.startLive(vscode.Uri.file(main), true);
  }

  private async startLive(target?: vscode.Uri, quiet = false): Promise<void> {
    const main = target ?? await resolveMainDocument(await this.activeDocument(), true);
    if (!main) {
      throw new Error("Could not find the main TeX file. Choose it with \"Tekai: Choose Main Document\" or add a % !TEX root comment.");
    }
    if (!quiet) { await this.saveSources(main); }
    const cwd = commandCwd(main);
    const config = this.configuration(main);
    const executable = await this.executable(main);
    const args = ["watch", main.fsPath, "--no-lint", "--report-json", ...await this.configArgs(main, cwd)];
    if (config.get("synctex.enabled", true)) { args.push("--synctex"); }
    const fast = config.get<string>("live.mode", "exact") === "fast";
    if (fast) {
      args.push("--preview");
      const idle = config.get<number | null>("preview.finalAfterIdleMs", 1500);
      if (idle !== null) { args.push("--final-after-idle-ms", String(idle)); }
      args.push(...config.get<string[]>("preview.extraArgs", []));
    } else {
      // The same options as an ordinary build, so either one reuses the other.
      args.push(...config.get<string[]>("build.extraArgs", []));
    }
    this.live?.stop();
    this.output.appendLine(`cwd: ${cwd}`);
    this.output.appendLine(`$ ${[executable, ...args].map((arg) => JSON.stringify(arg)).join(" ")}`);
    // Open the PDF once, and only for a user who just asked for it.
    let open = !quiet && config.get("preview.openAfterBuild", true);
    let first = !quiet;
    const session: LiveSession = new LiveSession(main.fsPath, cwd, executable, args, {
      event: (event) => {
        if (this.live !== session) { return; }
        const pdf = this.onLiveEvent(main, cwd, event, first);
        if (event.event === "built" || event.event === "failed" && !event.superseded) { first = false; }
        if (pdf && open) { open = false; this.background(this.showPdf(pdf, main)); }
      },
      log: (text) => this.output.append(text),
      ended: (error) => {
        if (this.live !== session) { return; }
        this.live = undefined;
        this.preview.setLive(undefined);
        this.setStatus({ live: false, busy: undefined });
        this.reportLiveEnd(error, main);
      },
    });
    this.live = session;
    this.setStatus({ live: true, busy: "live", failure: undefined });
    this.renderStatus();
    await this.context.workspaceState.update(LIVE_KEY, main.fsPath);
  }

  /** Returns the PDF when this event produced one that is worth opening. */
  private onLiveEvent(main: vscode.Uri, cwd: string, event: WatchEvent, first: boolean): vscode.Uri | undefined {
    // Prewarming and fragments are the CLI's own shortcuts. Their failures
    // always lead to a complete build, which has the answer that matters.
    if (event.event === "other" || event.kind === "prewarm" || event.event === "failed" && event.kind === "fragment") { return; }
    if (event.event === "started") {
      this.setStatus({ busy: "live" });
      this.preview.setState({ state: "building" });
      return;
    }
    if (event.event === "built") {
      this.clearFailure();
      this.recordBuild(main, cwd, event.report);
      const pdf = this.lastPdf!;
      this.preview.setLive(pdf);
      if (!event.report.skipped) { void this.preview.refresh(pdf, event.kind === "fragment"); }
      this.preview.setState({ state: "live", text: event.kind === "fragment" ? "Edited paragraph only. The full PDF follows."
        : event.report.skipped ? "Up to date" : `Updated in ${formatDuration(event.report.elapsed_ms)}` });
      return pdf;
    }
    if (event.superseded) {
      // Readable, one save behind, and already being replaced.
      if (this.lastPdf) { void this.preview.refresh(this.lastPdf, false); }
      return;
    }
    this.clearFailure();
    const detail = this.showFailure(main, event.error);
    this.preview.setState({ state: "error", text: detail });
    // Problems, the status bar and the PDF banner already say so. Interrupt
    // only when the user is waiting for a PDF that will not appear.
    if (first) { this.reportError(new Error(detail)); }
    return;
  }

  private reportLiveEnd(error: Error, main: vscode.Uri): void {
    if (error instanceof InstallationError) { this.reportError(error); return; }
    this.output.appendLine(`error: ${error.message}`);
    void vscode.window.showErrorMessage(`Tekai: ${error.message}`, "Restart Live", "Show Output").then((choice) => {
      if (choice === "Restart Live") { this.background(this.startLive(main)); }
      if (choice === "Show Output") { this.output.show(true); }
    });
  }

  private stopLive(): void {
    void this.context.workspaceState.update(LIVE_KEY, undefined);
    if (!this.live) { return; }
    this.live.stop();
    this.live = undefined;
    this.preview.setLive(undefined);
    this.preview.setState({ state: "idle", text: "Live is off" });
    this.setStatus({ live: false, busy: undefined });
  }

  private async showPdf(pdf: vscode.Uri, scope: vscode.Uri): Promise<void> {
    const viewer = this.configuration(scope).get<"tab" | "external">("preview.viewer", "tab");
    await this.preview.show(pdf, viewer);
  }

  private async openLastPdf(): Promise<void> {
    const document = vscode.window.activeTextEditor?.document;
    if (document && isTexDocument(document)) {
      const main = await resolveMainDocument(document, true);
      const known = main && this.pdfs.get(main.fsPath);
      if (known) { await this.showPdf(vscode.Uri.file(known), main!); return; }
    }
    if (!this.lastPdf) {
      if (document && isTexDocument(document)) { await this.build(false, document); return; }
      throw new Error("Open a TeX file and build it first.");
    }
    const scope = vscode.window.activeTextEditor?.document.uri ?? this.lastPdf;
    await this.showPdf(this.lastPdf, scope);
  }

  private rememberPdf(main: vscode.Uri, pdf: vscode.Uri): void {
    this.pdfs.set(main.fsPath, pdf.fsPath);
    void this.context.workspaceState.update("tekai.pdfs", [...this.pdfs]);
  }

  private async saveSources(main: vscode.Uri): Promise<void> {
    const directory = vscode.workspace.getWorkspaceFolder(main)?.uri.fsPath ?? path.dirname(main.fsPath);
    this.saving = true;
    try {
      for (const document of vscode.workspace.textDocuments) {
        const relative = path.relative(directory, document.fileName);
        if (relative.startsWith(`..${path.sep}`) || path.isAbsolute(relative)) { continue; }
        if (document.isDirty && document.uri.scheme === "file" && /\.(tex|ltx|bib|cls|sty)$/i.test(document.fileName)) {
          if (!await document.save()) { throw new Error(`Could not save ${document.fileName}`); }
        }
      }
    } finally { this.saving = false; }
  }

  private async forwardSync(): Promise<void> {
    const editor = vscode.window.activeTextEditor;
    const document = await this.activeDocument();
    const position = editor!.selection.active;
    const main = await resolveMainDocument(document, true);
    if (!main) { throw new Error("Could not determine the root TeX file."); }
    if (!this.configuration(main).get("synctex.enabled", true)) { throw new Error("Enable tekai.synctex.enabled and rebuild first."); }
    if (!this.pdfs.has(main.fsPath)) { await this.build(false, document); }
    const pdf = this.pdfs.get(main.fsPath);
    if (!pdf) { throw new Error("Build the document before using SyncTeX."); }
    if (!await hasSyncTeXMap(pdf)) {
      // Older builds or an output-directory clean may leave a remembered PDF without its map.
      await this.build(false, document);
    }
    const currentPdf = this.pdfs.get(main.fsPath)!;
    const output = await runSyncTeX(this.configuration(main).get("synctex.executable", "synctex"),
      ["view", "-i", `${position.line + 1}:${position.character + 1}:${document.uri.fsPath}`, "-o", currentPdf], path.dirname(main.fsPath));
    await this.preview.show(vscode.Uri.file(currentPdf), "tab", parseForwardSync(output));
  }

  private async inverseSync(pdf: vscode.Uri, point: PdfPosition): Promise<void> {
    if (!vscode.workspace.isTrusted) { return; }
    const main = [...this.pdfs].find(([, file]) => file === pdf.fsPath)?.[0];
    const cwd = main ? path.dirname(main) : commandCwd(pdf);
    const scope = main ? vscode.Uri.file(main) : pdf;
    const output = await runSyncTeX(this.configuration(scope).get("synctex.executable", "synctex"),
      ["edit", "-o", `${point.page}:${point.x}:${point.y}:${pdf.fsPath}`], cwd);
    const target = parseInverseSync(output, cwd);
    const document = await vscode.workspace.openTextDocument(vscode.Uri.file(target.file));
    await this.revealSource(document, new vscode.Position(target.line - 1, target.column - 1));
  }

  /** Reuse the editor that already shows the file. Never cover the PDF. */
  private async revealSource(document: vscode.TextDocument, target: vscode.Position): Promise<void> {
    const existing = vscode.window.visibleTextEditors.find((editor) => editor.document.uri.toString() === document.uri.toString());
    const editor = await vscode.window.showTextDocument(document, { viewColumn: existing?.viewColumn ?? vscode.ViewColumn.One, preview: false });
    const position = document.validatePosition(target);
    editor.selection = new vscode.Selection(position, position);
    editor.revealRange(new vscode.Range(position, position), vscode.TextEditorRevealType.InCenter);
  }

  private async health(): Promise<void> {
    const document = vscode.window.activeTextEditor?.document;
    const cwd = document ? commandCwd(document.uri) : vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? process.cwd();
    const executable = await this.executable(document?.uri);
    const result = await this.runProcess(executable, ["--version"], cwd, () => {});
    this.output.appendLine(result.stdout || result.stderr);
    try { this.output.appendLine(await runSyncTeX(this.configuration(document?.uri).get("synctex.executable", "synctex"), ["--version"], cwd)); }
    catch (error) { this.output.appendLine(String(error)); }
    this.output.show();
  }

  private runProcess(
    executable: string,
    args: string[],
    cwd: string,
    onStart: (child: ChildProcessWithoutNullStreams) => void,
  ): Promise<CommandResult> {
    this.output.appendLine(`cwd: ${cwd}`);
    this.output.appendLine(`$ ${[executable, ...args].map((arg) => JSON.stringify(arg)).join(" ")}`);
    return runCommand(executable, args, { cwd, onStart });
  }

  private readonly reported = new Set<string>();

  /** For helpers that run on every save. The same trouble is news only once. */
  private reportOnce(topic: string, error: unknown): void {
    const message = `${topic}: ${error instanceof Error ? error.message : String(error)}`;
    if (this.reported.has(message)) { this.output.appendLine(message); return; }
    this.reported.add(message);
    this.reportError(error);
  }

  private reportError(error: unknown): void {
    const message = error instanceof Error ? error.message : String(error);
    if (error instanceof CheckBlockedError) {
      this.output.appendLine(message);
      const actions = ["Show Problems", "Show Output", ...(error.retry ? ["Build with Warnings Once"] : [])];
      const notification = error.warningsOnly
        ? vscode.window.showWarningMessage(`Tekai: ${message}`, ...actions)
        : vscode.window.showErrorMessage(`Tekai: ${message}`, ...actions);
      void notification.then((choice) => {
        if (choice === "Show Problems") { void vscode.commands.executeCommand("workbench.actions.view.problems"); }
        if (choice === "Show Output") { this.output.show(true); }
        if (choice === "Build with Warnings Once" && error.retry) { this.background(error.retry()); }
      });
      return;
    }
    this.output.appendLine(`error: ${message}`);
    if (error instanceof InstallationError) {
      void vscode.window.showErrorMessage(`Tekai: ${message}`, error.remedyLabel, "Set Path").then(async (choice) => {
        if (choice === error.remedyLabel) {
          await vscode.env.clipboard.writeText(error.remedy);
          vscode.window.setStatusBarMessage(`$(check) Copied: ${error.remedy}`, 5000);
        }
        if (choice === "Set Path") { await vscode.commands.executeCommand("workbench.action.openSettings", "tekai.executable"); }
      });
      return;
    }
    if (error instanceof SyncTeXError && error.details) { this.output.appendLine(error.details); }
    void vscode.window.showErrorMessage(`Tekai: ${message}`, "Show Output").then((choice) => {
      if (choice === "Show Output") {
        this.output.show(true);
      }
    });
  }

  private background(operation: Promise<unknown>): void {
    void operation.catch((error) => this.reportError(error));
  }

  dispose(): void {
    // Closing the window is not turning Live off, so keep the remembered state.
    this.live?.stop();
    this.live = undefined;
    clearTimeout(this.busyTimer);
    this.buildProcess?.kill();
    this.lintGenerations.clear();
    for (const child of this.lintProcesses.values()) {
      child.kill();
    }
    this.lintProcesses.clear();
    for (const disposable of this.subscriptions.splice(0)) {
      disposable.dispose();
    }
  }
}

export function activate(context: vscode.ExtensionContext): void {
  new TekaiController(context);
}

export function deactivate(): void {
  // VS Code disposes the extension context subscriptions.
}
