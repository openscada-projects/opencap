# Monaco editor 0.58.0 (vendored, built, gzipped)

The script editor's code editor (D-200). These files are **built** from the `monaco-editor@0.58.0` npm package with
`engine/ui-vendor/monaco/build.sh` (esbuild 0.28.2, minified): the editor core and the JavaScript/TypeScript language
service only, no other languages. Each `.gz` is the minified file gzipped with `gzip -9n`; the engine serves it with
`Content-Encoding: gzip` under the name without `.gz`. Nothing here is edited by hand: rebuild to change it.

| File | What |
|---|---|
| `monaco.js.gz`, `monaco.css.gz` | editor core and TypeScript/JavaScript features |
| `ts.worker.js.gz` | the TypeScript language service (contains the TypeScript compiler, Apache-2.0) |
| `editor.worker.js.gz` | the base worker |
| `codicon.ttf.gz` | the codicon icon font (CC-BY-4.0, Microsoft, https://github.com/microsoft/vscode-codicons; attribution in `codicon-NOTICE.txt`) |
| `monaco-LICENSE.txt` | MIT licence of monaco-editor |
| `monaco-ThirdPartyNotices.txt` | the package's own notices (includes the TypeScript Apache-2.0 text) |

The page that uses them is `engine/ui/editor.html`, served with its own CSP (D-200).
