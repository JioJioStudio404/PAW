// @ts-check
//
// 发布的两项常量:公开仓库与出哪些平台。发布脚本、产物清单、在线更新清单与核对都从这里取。

/**
 * 公开仓库:每个发布版本的源码快照与 Releases 都在这里(平时开发在私有仓库)。发布脚本往这里发,
 * 在线更新从这里取 —— 单一来源,`check:release-key` 核对更新地址与两份 README 的下载链接。
 */
export const PUBLIC_REPOSITORY = 'JioJioStudio404/JioJio-PAW';

/** 出哪些平台的安装包(与 `release-artifact-manifest.js` 的平台键一致)。 */
export const RELEASE_PLATFORMS = Object.freeze(['windows-amd64', 'darwin-arm64', 'linux-amd64']);
