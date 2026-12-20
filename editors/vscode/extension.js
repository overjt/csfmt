'use strict';

const fs = require('fs');
const path = require('path');
const https = require('https');
const crypto = require('crypto');
const { execFile } = require('child_process');
const vscode = require('vscode');
const { LanguageClient, TransportKind } = require('vscode-languageclient/node');

const RELEASE_BASE_URL = 'https://github.com/overjt/csfmt/releases/latest/download';

/** @type {LanguageClient | undefined} */
let client;

/** @type {vscode.OutputChannel | undefined} */
let outputChannel;

/** @type {vscode.FileSystemWatcher | undefined} */
let configWatcher;

/**
 * Reads extension settings from VS Code workspace configuration.
 * @param {vscode.Uri | undefined} [resource]
 */
function getSettings(resource) {
  const config = vscode.workspace.getConfiguration('csfmt', resource);
  return {
    path: (config.get('path', 'csfmt') || 'csfmt').trim(),
    enableLsp: Boolean(config.get('enableLsp', true)),
    formatOnSave: Boolean(config.get('formatOnSave', false)),
  };
}

/**
 * Returns release archive metadata for the current OS and CPU architecture.
 * @returns {{ target: string, archiveExt: 'tar.gz' | 'zip', binaryName: string } | undefined}
 */
function getPlatformAsset() {
  const { platform, arch } = process;
  if (platform === 'darwin' && arch === 'arm64') {
    return { target: 'aarch64-apple-darwin', archiveExt: 'tar.gz', binaryName: 'csfmt' };
  }
  if (platform === 'darwin' && arch === 'x64') {
    return { target: 'x86_64-apple-darwin', archiveExt: 'tar.gz', binaryName: 'csfmt' };
  }
  if (platform === 'linux' && arch === 'x64') {
    return { target: 'x86_64-unknown-linux-gnu', archiveExt: 'tar.gz', binaryName: 'csfmt' };
  }
  if (platform === 'linux' && arch === 'arm64') {
    return { target: 'aarch64-unknown-linux-gnu', archiveExt: 'tar.gz', binaryName: 'csfmt' };
  }
  if (platform === 'win32' && arch === 'x64') {
    return { target: 'x86_64-pc-windows-msvc', archiveExt: 'zip', binaryName: 'csfmt.exe' };
  }
  return undefined;
}

/**
 * Returns the path where the extension stores its managed csfmt binary.
 * @param {vscode.ExtensionContext} context
 * @returns {string}
 */
function getManagedBinaryPath(context) {
  const binaryName = process.platform === 'win32' ? 'csfmt.exe' : 'csfmt';
  return path.join(context.globalStorageUri.fsPath, 'bin', binaryName);
}

/**
 * Checks whether a path points to an existing executable file.
 * @param {string} filePath
 * @returns {boolean}
 */
function isExecutableFile(filePath) {
  try {
    const stat = fs.statSync(filePath);
    if (!stat.isFile()) {
      return false;
    }
    if (process.platform !== 'win32') {
      fs.accessSync(filePath, fs.constants.X_OK);
    }
    return true;
  } catch {
    return false;
  }
}

/**
 * Searches PATH for an executable matching `command`.
 * @param {string} command
 * @returns {string | undefined}
 */
function findOnPath(command) {
  const pathEnv = process.env.PATH || '';
  const dirs = pathEnv.split(path.delimiter).filter(Boolean);
  const isWin = process.platform === 'win32';
  const extensions = isWin
    ? (process.env.PATHEXT || '.EXE;.CMD;.BAT;.COM')
        .split(';')
        .filter(Boolean)
    : [''];
  const hasExt = isWin && path.extname(command) !== '';

  for (const dir of dirs) {
    if (hasExt || !isWin) {
      const candidate = path.join(dir, command);
      if (isExecutableFile(candidate)) {
        return candidate;
      }
    } else {
      for (const ext of extensions) {
        const candidate = path.join(dir, command + ext);
        if (isExecutableFile(candidate)) {
          return candidate;
        }
      }
    }
  }
  return undefined;
}

/**
 * Resolves the csfmt executable from settings, PATH, or extension global storage.
 * @param {vscode.ExtensionContext} context
 * @param {string} configuredPath
 * @returns {string | undefined}
 */
function resolveServerCommand(context, configuredPath) {
  const hasSeparator = configuredPath.includes('/') || configuredPath.includes('\\');
  if (hasSeparator || path.isAbsolute(configuredPath)) {
    return isExecutableFile(configuredPath) ? configuredPath : undefined;
  }

  const fromPath = findOnPath(configuredPath);
  if (fromPath) {
    return fromPath;
  }

  if (configuredPath === 'csfmt' || configuredPath === 'csfmt.exe') {
    const managed = getManagedBinaryPath(context);
    if (isExecutableFile(managed)) {
      return managed;
    }
  }

  return undefined;
}

/**
 * Performs an HTTPS GET request following redirects and returns the incoming message.
 * @param {string} url
 * @param {number} [redirectsLeft]
 * @returns {Promise<import('http').IncomingMessage>}
 */
function httpsGetStream(url, redirectsLeft = 10) {
  return new Promise((resolve, reject) => {
    const req = https.get(
      url,
      { headers: { 'User-Agent': 'csfmt-vscode' } },
      (res) => {
        const status = res.statusCode || 0;
        if (
          status >= 300 &&
          status < 400 &&
          res.headers.location &&
          redirectsLeft > 0
        ) {
          res.resume();
          const nextUrl = new URL(res.headers.location, url).toString();
          resolve(httpsGetStream(nextUrl, redirectsLeft - 1));
          return;
        }
        if (status !== 200) {
          res.resume();
          reject(new Error(`HTTP ${status} while fetching ${url}`));
          return;
        }
        resolve(res);
      }
    );
    req.on('error', reject);
  });
}

/**
 * Downloads a URL into memory as a UTF-8 string.
 * @param {string} url
 * @returns {Promise<string>}
 */
async function downloadText(url) {
  const res = await httpsGetStream(url);
  return new Promise((resolve, reject) => {
    const chunks = [];
    res.on('data', (chunk) => chunks.push(chunk));
    res.on('end', () => resolve(Buffer.concat(chunks).toString('utf8')));
    res.on('error', reject);
  });
}

/**
 * Downloads a URL to a local file path.
 * @param {string} url
 * @param {string} destPath
 * @returns {Promise<void>}
 */
async function downloadFile(url, destPath) {
  const res = await httpsGetStream(url);
  return new Promise((resolve, reject) => {
    const out = fs.createWriteStream(destPath);
    res.on('error', (err) => {
      out.destroy();
      reject(err);
    });
    out.on('error', (err) => {
      res.destroy();
      reject(err);
    });
    out.on('finish', () => out.close(resolve));
    res.pipe(out);
  });
}

/**
 * Extracts the expected SHA-256 hex digest for `archiveName` from SHA256SUMS.txt.
 * @param {string} checksumsText
 * @param {string} archiveName
 * @returns {string | undefined}
 */
function parseExpectedSha256(checksumsText, archiveName) {
  for (const rawLine of checksumsText.split(/\r?\n/)) {
    const match = rawLine.match(/^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$/);
    if (match && match[2].trim() === archiveName) {
      return match[1].toLowerCase();
    }
  }
  return undefined;
}

/**
 * Computes the lowercase SHA-256 hex digest of a file.
 * @param {string} filePath
 * @returns {Promise<string>}
 */
function computeFileSha256(filePath) {
  return new Promise((resolve, reject) => {
    const hash = crypto.createHash('sha256');
    const stream = fs.createReadStream(filePath);
    stream.on('data', (chunk) => hash.update(chunk));
    stream.on('end', () => resolve(hash.digest('hex')));
    stream.on('error', reject);
  });
}

/**
 * Runs a child process command and resolves when it exits with code 0.
 * @param {string} command
 * @param {string[]} args
 * @param {import('child_process').ExecFileOptions} [options]
 * @returns {Promise<void>}
 */
function runCommand(command, args, options = {}) {
  return new Promise((resolve, reject) => {
    execFile(command, args, options, (err, _stdout, stderr) => {
      if (err) {
        const detail = stderr ? `: ${stderr.trim()}` : '';
        reject(new Error(`${command} failed${detail} (${err.message})`));
        return;
      }
      resolve();
    });
  });
}

/**
 * Extracts a `.tar.gz` or `.zip` release archive into `extractDir`.
 * @param {string} archivePath
 * @param {'tar.gz' | 'zip'} archiveExt
 * @param {string} extractDir
 * @returns {Promise<void>}
 */
async function extractArchive(archivePath, archiveExt, extractDir) {
  if (archiveExt === 'tar.gz') {
    await runCommand('tar', ['-xzf', archivePath, '-C', extractDir]);
    return;
  }

  await runCommand(
    'powershell',
    [
      '-NoProfile',
      '-NonInteractive',
      '-Command',
      'Expand-Archive -Path $env:CSFMT_ARCHIVE -DestinationPath $env:CSFMT_EXTRACT -Force',
    ],
    {
      env: {
        ...process.env,
        CSFMT_ARCHIVE: archivePath,
        CSFMT_EXTRACT: extractDir,
      },
    }
  );
}

/**
 * Searches `dir` recursively (up to `maxDepth`) for a file named `filename`.
 * @param {string} dir
 * @param {string} filename
 * @param {number} [maxDepth]
 * @returns {string | undefined}
 */
function findFileRecursive(dir, filename, maxDepth = 3) {
  if (maxDepth < 0) {
    return undefined;
  }
  const entries = fs.readdirSync(dir, { withFileTypes: true });
  for (const entry of entries) {
    const fullPath = path.join(dir, entry.name);
    if (entry.isFile() && entry.name === filename) {
      return fullPath;
    }
  }
  for (const entry of entries) {
    if (entry.isDirectory()) {
      const found = findFileRecursive(path.join(dir, entry.name), filename, maxDepth - 1);
      if (found) {
        return found;
      }
    }
  }
  return undefined;
}

/**
 * Downloads the latest csfmt release binary into extension global storage and starts the LSP.
 * @param {vscode.ExtensionContext} context
 * @returns {Promise<string | undefined>}
 */
async function downloadBinary(context) {
  const asset = getPlatformAsset();
  if (!asset) {
    vscode.window.showErrorMessage(
      `Prebuilt csfmt binaries are not available for ${process.platform}/${process.arch}. Build from source with 'cargo build --release --bin csfmt'.`
    );
    return undefined;
  }

  const archiveName = `csfmt-${asset.target}.${asset.archiveExt}`;
  const archiveUrl = `${RELEASE_BASE_URL}/${archiveName}`;
  const checksumsUrl = `${RELEASE_BASE_URL}/SHA256SUMS.txt`;
  const storageRoot = context.globalStorageUri.fsPath;
  const destPath = getManagedBinaryPath(context);

  try {
    await vscode.window.withProgress(
      {
        location: vscode.ProgressLocation.Notification,
        title: `Downloading ${archiveName}...`,
        cancellable: false,
      },
      async (progress) => {
        await stopClient();
        fs.mkdirSync(storageRoot, { recursive: true });
        const tmpDir = fs.mkdtempSync(path.join(storageRoot, 'download-'));

        try {
          const archivePath = path.join(tmpDir, archiveName);
          const extractDir = path.join(tmpDir, 'extract');
          fs.mkdirSync(extractDir, { recursive: true });

          outputChannel.appendLine(`[csfmt] Downloading ${archiveUrl}`);
          progress.report({ message: 'Fetching release archive...' });
          await downloadFile(archiveUrl, archivePath);

          progress.report({ message: 'Verifying SHA256 checksum...' });
          outputChannel.appendLine(`[csfmt] Fetching ${checksumsUrl}`);
          const checksumsText = await downloadText(checksumsUrl);
          const expectedSha = parseExpectedSha256(checksumsText, archiveName);
          if (!expectedSha) {
            throw new Error(`Checksum entry for ${archiveName} not found in SHA256SUMS.txt.`);
          }

          const actualSha = await computeFileSha256(archivePath);
          if (actualSha !== expectedSha) {
            throw new Error(
              `SHA256 mismatch for ${archiveName} (expected ${expectedSha}, got ${actualSha}).`
            );
          }

          progress.report({ message: 'Extracting binary...' });
          await extractArchive(archivePath, asset.archiveExt, extractDir);

          const extractedBin = findFileRecursive(extractDir, asset.binaryName);
          if (!extractedBin) {
            throw new Error(`Binary '${asset.binaryName}' not found inside ${archiveName}.`);
          }

          fs.mkdirSync(path.dirname(destPath), { recursive: true });
          fs.copyFileSync(extractedBin, destPath);
          if (process.platform !== 'win32') {
            fs.chmodSync(destPath, 0o755);
          }

          outputChannel.appendLine(`[csfmt] Installed binary to ${destPath}`);
        } finally {
          fs.rmSync(tmpDir, { recursive: true, force: true });
        }
      }
    );

    vscode.window.setStatusBarMessage('csfmt binary downloaded successfully', 4000);
    await startClient(context, { promptDownload: false, binaryOverride: destPath });
    return destPath;
  } catch (err) {
    outputChannel.appendLine(`[csfmt] Failed to download csfmt binary: ${err}`);
    vscode.window.showErrorMessage(`Failed to download csfmt binary: ${err.message || err}`);
    return undefined;
  }
}

/**
 * Starts the `csfmt lsp` Language Server over stdio if enabled.
 * @param {vscode.ExtensionContext} context
 * @param {{ promptDownload?: boolean, binaryOverride?: string }} [options]
 * @returns {Promise<void>}
 */
async function startClient(context, options = {}) {
  const settings = getSettings();
  if (!settings.enableLsp) {
    outputChannel.appendLine('[csfmt] LSP is disabled via csfmt.enableLsp=false.');
    return;
  }

  const commandPath =
    options.binaryOverride || resolveServerCommand(context, settings.path);

  if (!commandPath) {
    outputChannel.appendLine(
      `[csfmt] Executable '${settings.path}' was not found in PATH or extension storage.`
    );
    if (options.promptDownload) {
      const action = await vscode.window.showWarningMessage(
        `csfmt binary ('${settings.path}') was not found. Download the latest release automatically?`,
        'Download csfmt'
      );
      if (action === 'Download csfmt') {
        await downloadBinary(context);
      }
    }
    return;
  }

  /** @type {import('vscode-languageclient/node').ServerOptions} */
  const serverOptions = {
    command: commandPath,
    args: ['lsp'],
    transport: TransportKind.stdio,
  };

  configWatcher = vscode.workspace.createFileSystemWatcher('**/{.editorconfig,.globalconfig}');

  /** @type {import('vscode-languageclient/node').LanguageClientOptions} */
  const clientOptions = {
    documentSelector: [{ scheme: 'file', language: 'csharp' }],
    synchronize: {
      fileEvents: configWatcher,
    },
    outputChannel,
  };

  client = new LanguageClient(
    'csfmt',
    'csfmt Language Server',
    serverOptions,
    clientOptions
  );

  outputChannel.appendLine(`[csfmt] Starting language server: ${commandPath} lsp`);
  try {
    await client.start();
  } catch (err) {
    outputChannel.appendLine(`[csfmt] Failed to start language server: ${err}`);
    const action = await vscode.window.showErrorMessage(
      `Failed to start csfmt language server ('${commandPath} lsp'). Verify that csfmt is installed or configure 'csfmt.path'.`,
      'Download csfmt'
    );
    await stopClient();
    if (action === 'Download csfmt') {
      await downloadBinary(context);
    }
  }
}

/**
 * Stops the active LanguageClient and disposes its file watcher.
 * @returns {Promise<void>}
 */
async function stopClient() {
  if (configWatcher) {
    configWatcher.dispose();
    configWatcher = undefined;
  }

  if (!client) {
    return;
  }

  const activeClient = client;
  client = undefined;
  try {
    await activeClient.stop();
  } catch (err) {
    outputChannel.appendLine(`[csfmt] Error while stopping language server: ${err}`);
  }
}

/**
 * Restarts the `csfmt lsp` Language Server.
 * @param {vscode.ExtensionContext} context
 * @returns {Promise<void>}
 */
async function restartClient(context) {
  outputChannel.appendLine('[csfmt] Restarting language server...');
  await stopClient();
  await startClient(context, { promptDownload: true });
}

/**
 * Activates the csfmt VS Code extension.
 * @param {vscode.ExtensionContext} context
 */
async function activate(context) {
  outputChannel = vscode.window.createOutputChannel('csfmt');
  context.subscriptions.push(outputChannel);

  context.subscriptions.push(
    vscode.commands.registerCommand('csfmt.restartServer', async () => {
      await restartClient(context);
      const settings = getSettings();
      if (settings.enableLsp && client) {
        vscode.window.setStatusBarMessage('csfmt language server restarted', 3000);
      }
    })
  );

  context.subscriptions.push(
    vscode.commands.registerCommand('csfmt.downloadBinary', async () => {
      await downloadBinary(context);
    })
  );

  context.subscriptions.push(
    vscode.workspace.onDidChangeConfiguration(async (event) => {
      if (
        event.affectsConfiguration('csfmt.path') ||
        event.affectsConfiguration('csfmt.enableLsp')
      ) {
        await restartClient(context);
      }
    })
  );

  context.subscriptions.push(
    vscode.workspace.onWillSaveTextDocument((event) => {
      const document = event.document;
      if (document.languageId !== 'csharp' || document.uri.scheme !== 'file') {
        return;
      }

      const settings = getSettings(document.uri);
      if (!settings.formatOnSave || !client) {
        return;
      }

      const editor = vscode.window.activeTextEditor;
      const tabSize =
        editor && editor.document === document && typeof editor.options.tabSize === 'number'
          ? editor.options.tabSize
          : 4;
      const insertSpaces =
        editor && editor.document === document && typeof editor.options.insertSpaces === 'boolean'
          ? editor.options.insertSpaces
          : true;

      event.waitUntil(
        vscode.commands
          .executeCommand('vscode.executeFormatDocumentProvider', document.uri, {
            tabSize,
            insertSpaces,
          })
          .then((edits) => (Array.isArray(edits) ? edits : []))
      );
    })
  );

  await startClient(context, { promptDownload: true });
}

/**
 * Deactivates the csfmt VS Code extension.
 * @returns {Promise<void>}
 */
async function deactivate() {
  await stopClient();
}

module.exports = {
  activate,
  deactivate,
};
