// @ts-check
//
// 发布的三项常量:公开仓库、出哪些平台、发布页上放哪些文件。发布脚本、产物清单、在线更新清单与核对都从这里取。

/**
 * 公开仓库:每个发布版本的源码快照与 Releases 都在这里(平时开发在私有仓库)。发布脚本往这里发,
 * 在线更新从这里取 —— 单一来源,`check:release-key` 核对更新地址与两份 README 的下载链接。
 * ⛔ 2026-10-24 由 `JioJio-PAW` 改名而来:1.25.0 内置的更新地址还是旧名字,全靠 GitHub 的改名跳转 ——
 *    这个账号下永远不能再建名叫 `JioJio-PAW` 的仓库(建了跳转就失效,1.25.0 的用户再也收不到更新)。
 */
export const PUBLIC_REPOSITORY = 'JioJioStudio404/PAW';

/** 出哪些平台的安装包(与 `release-artifact-manifest.js` 的平台键一致)。 */
export const RELEASE_PLATFORMS = Object.freeze(['windows-amd64', 'darwin-arm64', 'linux-amd64']);

/**
 * ⭐ 发布页上的附件:各平台的安装包 + 应用内更新要用的两个文件(更新清单 `latest.json`,与它指向的
 * macOS 更新包 `.tar.gz`)。精简版、AppImage、产物清单与 `.minisig` 照常构建、签名、核对,但不发布 ——
 * 源码已开源,需要别的形式自行打包。应用内更新的签名就写在 `latest.json` 里,不读 `.minisig`。
 * `publish-github-release.js` 只上传这些;更新清单里的每个下载地址都必须指向其中一个文件(发布时核对)。
 */
export const PUBLISHED_FILES = Object.freeze([
  'jiojiopaw-windows-amd64-full.exe',
  'jiojiopaw-windows-amd64-full.msi',
  'jiojiopaw-darwin-arm64-full.dmg',
  'jiojiopaw-darwin-arm64-full.tar.gz',
  'jiojiopaw-linux-amd64-full.deb',
  'jiojiopaw-linux-amd64-full.rpm',
  'latest.json',
]);
