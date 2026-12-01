#!/bin/sh
# Rebuilds engine/ui/vendor/monaco-<version>/ : the Monaco editor core plus the JavaScript/TypeScript language service,
# minified and gzipped (served with Content-Encoding: gzip). Build time only (npm, esbuild); nothing here runs in the engine.
# Pinned versions: change them here, in D-200's follow-up note and in engine/ui/vendor/monaco-*/README.md together.
set -e
MONACO=0.58.0
ESBUILD=0.28.2
here="$(cd "$(dirname "$0")" && pwd)"
dest="$here/../../ui/vendor/monaco-$MONACO"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"
echo '{"name":"monaco-vendor","private":true}' > package.json
npm i --no-audit --no-fund --save-exact "monaco-editor@$MONACO" "esbuild@$ESBUILD" >/dev/null
node "$here/monaco-entry-gen.js" > entry.js
E=node_modules/.bin/esbuild
mkdir -p out
$E entry.js --bundle --minify --format=iife --outfile=out/monaco.js --loader:.ttf=file --asset-names=[name] --log-level=error
$E node_modules/monaco-editor/esm/vs/editor/editor.worker.js --bundle --minify --format=iife --outfile=out/editor.worker.js --log-level=error
$E node_modules/monaco-editor/esm/vs/language/typescript/ts.worker.js --bundle --minify --format=iife --outfile=out/ts.worker.js --log-level=error
mkdir -p "$dest"
for f in monaco.js monaco.css editor.worker.js ts.worker.js codicon.ttf; do gzip -9n -c "out/$f" > "$dest/$f.gz"; done
cp node_modules/monaco-editor/LICENSE "$dest/monaco-LICENSE.txt"
cp node_modules/monaco-editor/ThirdPartyNotices.txt "$dest/monaco-ThirdPartyNotices.txt"
ls -l "$dest"
