# Vendored JavaScript

Cargo embeds the committed bundle; a normal build needs no Node or npm.

## MathJax

`mathjax.min.js` contains MathJax 3.2.2 (`mathjax-full`, Apache-2.0) with the
TeX input jax (all packages except `autoload` and `require`, which need
MathJax's run-time loader), the SVG output jax with `fontCache: 'none'` so every
SVG is self-contained, and the DOM-free `liteAdaptor`. It defines one global,
`limpidTex2Svg(latex, display)`, returning JSON (`svg`, `widthEx`, `heightEx`,
`baselineEx`, or `error`). `limpid-core` embeds it with `include_str!` and runs
it under QuickJS (`rquickjs`); no Node is needed at build or run time. License
notices are in `MATHJAX_NOTICES.md`.

To rebuild it outside the normal Cargo build (use a directory with its own
`package.json`, or npm installs into the nearest parent project):

```sh
mkdir -p ~/.cache/limpid-mathjax && cd ~/.cache/limpid-mathjax
echo '{"private":true}' > package.json
npm install --no-save --package-lock=false mathjax-full@3.2.2 esbuild@0.28.2
cp <repo>/vendor/mathjax-entry.js entry.js
./node_modules/.bin/esbuild entry.js --bundle --minify --format=iife \
  --target=es2020 --legal-comments=none --outfile=<repo>/vendor/mathjax.min.js
```
