#!/bin/sh
# Builds the two editor bundles into ./out (npm + esbuild, build-time only; nothing here is part of the engine build).
# Monaco 0.58.0 and CodeMirror 6 are MIT. Usage: ./build.sh   then   node serve.js
set -e
cd "$(dirname "$0")"
mkdir -p .build out/monaco out/cm
cd .build
[ -f package.json ] || echo "{\"name\":\"ide-spike\",\"private\":true}" > package.json
npm i --no-audit --no-fund monaco-editor@0.58.0 esbuild codemirror @codemirror/lang-javascript @codemirror/autocomplete @codemirror/lint @codemirror/merge @codemirror/theme-one-dark @codemirror/commands >/dev/null
cp ../cm-entry.js .
E=node_modules/.bin/esbuild
$E cm-entry.js --bundle --minify --format=iife --outfile=../out/cm/cm.js --log-level=error
# Monaco: the editor core and the JavaScript/TypeScript language service only (no other languages, no CSS/HTML/JSON services)
node ../monaco-entry-gen.js > monaco-entry.js
$E monaco-entry.js --bundle --minify --format=iife --outfile=../out/monaco/monaco.js --loader:.ttf=file --asset-names=[name] --log-level=error
$E node_modules/monaco-editor/esm/vs/editor/editor.worker.js --bundle --minify --format=iife --outfile=../out/monaco/editor.worker.js --log-level=error
$E node_modules/monaco-editor/esm/vs/language/typescript/ts.worker.js --bundle --minify --format=iife --outfile=../out/monaco/ts.worker.js --log-level=error
ls -l ../out/cm ../out/monaco
