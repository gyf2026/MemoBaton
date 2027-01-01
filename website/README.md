# MemoBaton website / 官网

Open [index.html](index.html) in a browser with the repository intact, or use the local preview below. The site uses the shared product icon, screenshots and handoff demo in [docs/assets](../docs/assets/). The demo contains fictional project data.

在完整仓库中直接用浏览器打开 `website/index.html` 即可预览。也可以在仓库根目录运行以下命令，验证 GitHub Pages 项目子路径。无需安装 Node.js。

```bash
preview=$(mktemp -d)
bash website/build.sh "$preview/MemoBaton"
python3 -m http.server 8080 --bind 127.0.0.1 --directory "$preview"
```

- [English](http://127.0.0.1:8080/MemoBaton/?lang=en)
- [中文](http://127.0.0.1:8080/MemoBaton/?lang=zh)

The browser language selects English or Chinese on first visit. Use the header switch or set `?lang=en` or `?lang=zh`. Press Ctrl+C to stop the preview.

## Static build / 静态构建

Run `bash website/build.sh OUTPUT_DIRECTORY` from the repository root. Choose a new or empty directory. The script copies only the website and its assets. It does not publish them. Test both languages, screenshots, playback, keyboard navigation, and the links to the repository before deployment.

构建脚本只复制网页及所需素材，不会发布。输出目录需为空或尚未创建。部署前请核对双语内容、图片、演示播放、键盘导航及仓库文档链接。

## GitHub Pages

The [documentation workflow](../.github/workflows/website.yml) checks the build on pushes and pull requests. Publishing requires a public repository with Pages configured to use GitHub Actions. To publish, run **Documentation and website** manually from `main` and select **Publish**. A normal push does not publish a site.

推送和拉取请求只检查构建。仓库公开并将 Pages 来源设置为 GitHub Actions 后，才可在主分支手动运行上述工作流，勾选发布选项。
