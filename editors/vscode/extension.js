'use strict';

const vscode = require('vscode');
const { LanguageClient, TransportKind } = require('vscode-languageclient/node');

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
 * Starts the `csfmt lsp` Language Server over stdio if enabled.
 * @returns {Promise<void>}
 */
async function startClient() {
  const settings = getSettings();
  if (!settings.enableLsp) {
    outputChannel.appendLine('[csfmt] LSP is disabled via csfmt.enableLsp=false.');
    return;
  }

  /** @type {import('vscode-languageclient/node').ServerOptions} */
  const serverOptions = {
    command: settings.path,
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

  outputChannel.appendLine(`[csfmt] Starting language server: ${settings.path} lsp`);
  try {
    await client.start();
  } catch (err) {
    outputChannel.appendLine(`[csfmt] Failed to start language server: ${err}`);
    vscode.window.showErrorMessage(
      `Failed to start csfmt language server ('${settings.path} lsp'). Verify that csfmt is installed or configure 'csfmt.path'.`
    );
    await stopClient();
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
 * @returns {Promise<void>}
 */
async function restartClient() {
  outputChannel.appendLine('[csfmt] Restarting language server...');
  await stopClient();
  await startClient();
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
      await restartClient();
      const settings = getSettings();
      if (settings.enableLsp && client) {
        vscode.window.setStatusBarMessage('csfmt language server restarted', 3000);
      }
    })
  );

  context.subscriptions.push(
    vscode.workspace.onDidChangeConfiguration(async (event) => {
      if (
        event.affectsConfiguration('csfmt.path') ||
        event.affectsConfiguration('csfmt.enableLsp')
      ) {
        await restartClient();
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

  await startClient();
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
