# MemoBaton Website

Static bilingual landing page built with plain HTML, CSS, and JS — no Node.js required for building. It reuses the shared icon, screenshots, and handoff animations from [docs/assets](../docs/assets/).

## Local preview

Open [index.html](index.html) directly inside a complete repository checkout, or build and preview the GitHub Pages subpath layout from the repository root:

```bash
preview=$(mktemp -d)
bash website/build.sh "$preview/MemoBaton"
python3 -m http.server 8080 --bind 127.0.0.1 --directory "$preview"
```

- [English](http://127.0.0.1:8080/MemoBaton/?lang=en)
- [中文](http://127.0.0.1:8080/MemoBaton/?lang=zh)

## Localized media

English and Chinese use separate captures under [docs/assets/demo](../docs/assets/demo/). Capture the English desktop screenshot and GIF after switching the desktop console language to English.

| Language | Desktop | Mobile | Handoff GIF |
|---|---|---|---|
| English | `desktop.png` | `mobile.png` | `handoff.gif` |
| 中文 | `desktop.zh-CN.png` | `mobile.zh-CN.png` | `handoff.zh-CN.gif` |

## Static build & GitHub Pages

Run `bash website/build.sh OUTPUT_DIRECTORY` (empty or non-existent directory) from the repository root to export only the site and required assets.

The [Documentation and website workflow](../.github/workflows/website.yml) checks links and builds on pushes and pull requests. To publish to GitHub Pages, configure Pages to use GitHub Actions and manually run the workflow from `main` with **Publish** checked.
