// Prints the Monaco entry: editor.main.js of the installed monaco-editor minus every language but JavaScript/TypeScript.
const fs = require("fs"), path = require("path");
const dir = path.resolve("node_modules/monaco-editor/esm/vs/editor"), main = fs.readFileSync(path.join(dir, "editor.main.js"), "utf8").split("\n");
const keep = main.filter(l => l.startsWith("import") && !l.includes("monaco-lsp-client") && !/languages\/(definitions|features)\/(?!javascript|typescript)/.test(l) && !/^import \* as .*_(css|html|json)_/.test(l));
const abs = keep.map(l => l.replace(/(['"])(\.\.?\/[^'"]+)\1/, (_, q, p) => q + path.resolve(dir, p).split(path.sep).join("/") + q));
const tsReg = path.resolve(dir, "../languages/features/typescript/register.js").split(path.sep).join("/");
abs.push("import * as tsFeatures from '" + tsReg + "';");
abs.push("import * as monacoApi from '" + path.join(dir, "editor.api.js").split(path.sep).join("/") + "';", "window.monaco = Object.assign({}, monacoApi, { typescript: tsFeatures });");
console.log(abs.join("\n"));
