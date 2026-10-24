//! 协议版本单源(§三 §5 · 线格式权威)。
//!
//! `major.minor` 打包进一个 `u16`,承载于 `SvcEnvelope.proto_version`。**版本常量只在此定义**
//! (`envelope.rs`/`lib.rs` 只 re-export,不另立),黄金向量以打包值为准 —— 根治 CVR「精确版本
//! 匹配→每次升级两次 UAC」的头号 bug 源(D3:松版本兼容矩阵)。

/// proto 主版本。跨此值不兼容 → 引导 repair/重装(D3)。
/// **v3**:结构化 DelayTest/request-id/deadline/CancelDelay 与独立 delay lane 是
/// 破坏性线上变更，和 service 实读 config hash + health 确认同一重装波落地。
///
/// **v4**:新增 `SvcRequest::ReloadAppliedConfig` —— 服务模式下让在跑的核热重载,
/// 更新订阅不再必然掉线。新增线上枚举变体按本模块策略必须 bump major。
///
/// ⚠ **它意味着一次强制服务重装**(新 GUI + major-3 旧服务会被版本门拒)。
/// 已核实这一代价的两个前提都不成立:①测速的 wire 变体(`DelayTestV3`/
/// `CancelDelay`)**早已在 proto 3 里**,不存在"不久后还要再装一次";②产品尚未发布,
/// 实际的测试方式就是删掉重装 ⇒「不让用户装两次」当前没有主语。
pub const PROTO_MAJOR: u16 = 4;
/// proto 次版本。同 `major` 内向后兼容(仅允许「结构体尾字段追加」;新增线上枚举变体须 bump major)。
///
/// **起它也标「服务端行为的代次」**:线格式不变、但 GUI 依赖的服务端行为改了
/// (例如净化规则、预检报错)⇒ minor +1。GUI 见到同 major、更低 minor 的服务 ⇒ 照常可用,
/// 但提示「系统组件需要更新」([`service_is_outdated`]);不拒绝连接(不触发强制重装)。
///
/// - **v4.1**:`WireGuard` / `MASQUE` 节点的内联私钥按类型保留(此前被净化删掉,
///   开 TUN 用 WARP 节点时内核拒收整份配置);预检失败时带回内核第一行错误。
pub const PROTO_MINOR: u16 = 1;
/// 打包版本 = `(major << 8) | minor`。`SvcEnvelope.proto_version` 承载此值(当前 = 1025)。
pub const SVC_PROTO_VERSION: u16 = (PROTO_MAJOR << 8) | PROTO_MINOR;

/// 取打包版本的 `major` 字节。
#[must_use]
pub const fn major_of(v: u16) -> u16 {
    v >> 8
}

/// 取打包版本的 `minor` 字节。
#[must_use]
pub const fn minor_of(v: u16) -> u16 {
    v & 0xFF
}

/// 服务与本端同 `major`、但 `minor` 更低 ⇒ 服务是旧一代(能用,但缺新行为)⇒ GUI 提示更新。
/// `major` 不同不归这里管(那是 [`is_compatible`] 的「不兼容」);服务 `minor` 更高也不算旧。
#[must_use]
pub const fn service_is_outdated(server_v: u16) -> bool {
    major_of(server_v) == PROTO_MAJOR && minor_of(server_v) < PROTO_MINOR
}

/// 同 `major` = 兼容(直接复用驻留服务);`major` 不同才要求 repair/重装(D3)。
/// `minor` 差异忽略(接收方对更高 minor 的增量语义按 postcard 追加字段容忍处理,见 §三 §5 / H3)。
#[must_use]
pub const fn is_compatible(server_v: u16, client_major: u16) -> bool {
    major_of(server_v) == client_major
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_value_is_stable() {
        // 黄金常量:打包值必须是 1025(major=4,minor=1),不得回退。
        // 热重载把 major 从 3 提到 4(新增 `ReloadAppliedConfig` 线上变体);
        // 把 minor 从 0 提到 1(服务端行为换代,线格式不变)。
        assert_eq!(SVC_PROTO_VERSION, 1025);
        assert_eq!(SVC_PROTO_VERSION, (4u16 << 8) | 1);
    }

    /// 4.0 的旧服务对 4.1 的 GUI 仍兼容(不强制重装),但必须被认出是旧一代。
    #[test]
    fn a_lower_minor_service_is_compatible_but_outdated() {
        let old = 4u16 << 8;
        assert!(is_compatible(old, PROTO_MAJOR));
        assert!(service_is_outdated(old));
        assert!(!service_is_outdated(SVC_PROTO_VERSION));
        // 更新的服务不算旧;major 不同是「不兼容」,不在这里报。
        assert!(!service_is_outdated((PROTO_MAJOR << 8) | (PROTO_MINOR + 1)));
        assert!(!service_is_outdated(3 << 8));
        assert!(!service_is_outdated((PROTO_MAJOR + 1) << 8));
    }

    /// ⭐ **bump major 就必须重装服务** —— 这条断言的作用是让那件事**显式**。
    ///
    /// 旧服务(major 3)对新 GUI(major 4)必须**被拒**,而不是"看起来能用"。
    /// 版本门是 `is_compatible`,它只看 major;下面把 P3 这一跳的两个方向都钉住。
    #[test]
    fn proto4_refuses_a_proto3_service() {
        assert!(
            !is_compatible((3 << 8) | 0, PROTO_MAJOR),
            "major-3 的旧服务必须被 major-4 的 GUI 拒绝 —— 否则 ReloadAppliedConfig 会被解成别的变体"
        );
        assert!(
            !is_compatible(SVC_PROTO_VERSION, 3),
            "major-4 的新服务也必须拒绝 major-3 的旧 GUI(双向)"
        );
    }

    #[test]
    fn pack_unpack_is_inverse() {
        assert_eq!(major_of(SVC_PROTO_VERSION), PROTO_MAJOR);
        assert_eq!(minor_of(SVC_PROTO_VERSION), PROTO_MINOR);
        // 一般性:任意 major/minor 打包后可无损拆回。
        for major in 0u16..=3 {
            for minor in 0u16..=5 {
                let packed = (major << 8) | minor;
                assert_eq!(major_of(packed), major);
                assert_eq!(minor_of(packed), minor);
            }
        }
    }

    #[test]
    fn compatibility_is_major_only() {
        // 同 major → 兼容,minor 差异忽略。
        assert!(is_compatible(SVC_PROTO_VERSION, PROTO_MAJOR));
        assert!(is_compatible((1 << 8) | 7, 1)); // 更高 minor 仍兼容
                                                 // major 不同 → 不兼容。
        assert!(!is_compatible(SVC_PROTO_VERSION, 1));
        assert!(!is_compatible((2 << 8) | 0, 3));
    }
}
