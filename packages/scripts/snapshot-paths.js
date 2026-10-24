// @ts-check
/**
 * PAW · 源码快照里**不带**的路径
 *
 * 公开仓库只收不带历史的源码快照。下面这些是私有仓库独有的开发说明、本机工具与快照扫描的私有名单,
 * 构建用不到,快照里不带;快照导出与内部记号守卫都从这里取,只有这一份。
 *
 * 以 `/` 结尾的是目录前缀,其余是精确路径(仓库内相对路径,`/` 分隔)。
 */

export const NOT_IN_SNAPSHOT = Object.freeze([
    'FEATURES.md',
    '.circleci/README.md',
    '.circleci/ci.mjs',
    '.circleci/token.env.example',
    'scripts/sub-compat-ab/',
    'release-notes/',
    'packages/scripts/snapshot-denylist.txt',
]);

/**
 * @param {string} path 仓库内相对路径,`/` 分隔
 * @returns {boolean} 这个路径进不进源码快照
 */
export function inSnapshot(path) {
    return !NOT_IN_SNAPSHOT.some((entry) => (entry.endsWith('/') ? path.startsWith(entry) : path === entry));
}
